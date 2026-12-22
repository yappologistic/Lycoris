//! Submodules: the list against `git submodule status`, and init, update and sync.

use lycoris_git::{Interrupt, Repository, Submodule, SubmoduleState};
use lycoris_testkit::{TestRepo, git_in};

use crate::support::open;

/// A library repository and a superproject that has it twice as a submodule (one path with a
/// space), committed. Local-path submodules need `protocol.file.allow`, set in each
/// fixture's own global configuration.
fn fixture() -> (TestRepo, TestRepo) {
    let library = TestRepo::script("write lib.txt one\ncommit lib one");
    let superproject = TestRepo::script("write a.txt one\ncommit first");
    superproject.git(&["config", "--global", "protocol.file.allow", "always"]);
    let url = library.path().to_str().unwrap();
    superproject.git(&["submodule", "--quiet", "add", url, "deps/my lib"]);
    superproject.git(&["submodule", "--quiet", "add", url, "deps/two"]);
    superproject.git(&["commit", "-q", "-m", "add submodules"]);
    (library, superproject)
}

/// git's own verdict: the flag and path of every line of `git submodule status`.
fn oracle(repo: &TestRepo) -> Vec<(char, String, String)> {
    repo.git(&["submodule", "status"])
        .lines()
        .map(|line| {
            let flag = line.chars().next().unwrap();
            let (oid, rest) = line[1..].split_once(' ').unwrap();
            let path = rest.rsplit_once(" (").map_or(rest, |(path, _)| path);
            (flag, oid.to_owned(), path.to_owned())
        })
        .collect()
}

fn flag(state: SubmoduleState) -> char {
    match state {
        SubmoduleState::NotInitialized => '-',
        SubmoduleState::UpToDate => ' ',
        SubmoduleState::OutOfDate => '+',
        SubmoduleState::Conflicted => 'U',
    }
}

/// The engine's list in the oracle's shape: the flag, the commit `git submodule status`
/// prints (the checked-out one, or the recorded one when nothing is checked out) and the path.
fn listed(engine: &Repository) -> Vec<(char, String, String)> {
    engine
        .submodules()
        .unwrap()
        .into_iter()
        .map(|submodule| {
            let shown = submodule.checked_out.or(submodule.recorded).unwrap();
            (
                flag(submodule.state),
                shown.to_string(),
                submodule.path.to_string(),
            )
        })
        .collect()
}

fn by_path<'a>(submodules: &'a [Submodule], path: &str) -> &'a Submodule {
    submodules
        .iter()
        .find(|submodule| submodule.path == path)
        .unwrap()
}

#[test]
fn a_repository_without_submodules_lists_none_without_a_process() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let engine = open(&repo);
    let since = lycoris_git::command_log().recorded();

    assert_eq!(engine.submodules().unwrap(), []);

    assert_eq!(lycoris_git::command_log().recorded(), since);
}

#[test]
fn the_list_matches_git_with_recorded_and_checked_out_commits() {
    let (library, repo) = fixture();
    let engine = open(&repo);
    let first = library.rev_parse("HEAD");

    let fresh = engine.submodules().unwrap();

    assert_eq!(listed(&engine), oracle(&repo));
    assert_eq!(fresh.len(), 2);
    let spaced = by_path(&fresh, "deps/my lib");
    assert_eq!(spaced.name, "deps/my lib");
    assert_eq!(spaced.url, library.path().to_str().unwrap());
    assert_eq!(spaced.state, SubmoduleState::UpToDate);
    assert_eq!(
        spaced.recorded.map(|oid| oid.to_string()),
        Some(first.clone())
    );
    assert_eq!(spaced.checked_out, spaced.recorded);

    // The library moves on and one submodule follows it: checked out differs from recorded.
    library.run("write lib.txt two\ncommit lib two");
    let second = library.rev_parse("HEAD");
    git_in(
        &repo.path().join("deps/two"),
        &["-c", "protocol.file.allow=always", "pull", "-q"],
    );

    let moved = engine.submodules().unwrap();

    assert_eq!(listed(&engine), oracle(&repo));
    let two = by_path(&moved, "deps/two");
    assert_eq!(two.state, SubmoduleState::OutOfDate);
    assert_eq!(two.recorded.map(|oid| oid.to_string()), Some(first));
    assert_eq!(two.checked_out.map(|oid| oid.to_string()), Some(second));
    assert_eq!(
        by_path(&moved, "deps/my lib").state,
        SubmoduleState::UpToDate
    );
}

#[test]
fn update_checks_out_the_recorded_commit_again() {
    let (library, repo) = fixture();
    let engine = open(&repo);
    library.run("write lib.txt two\ncommit lib two");
    git_in(
        &repo.path().join("deps/two"),
        &["-c", "protocol.file.allow=always", "pull", "-q"],
    );
    assert_eq!(
        by_path(&engine.submodules().unwrap(), "deps/two").state,
        SubmoduleState::OutOfDate
    );

    engine
        .update_submodules(
            &["deps/two".into()],
            engine.env(),
            &Interrupt::new(),
            |_| {},
        )
        .unwrap();

    assert_eq!(listed(&engine), oracle(&repo));
    assert!(oracle(&repo).iter().all(|(flag, _, _)| *flag == ' '));
    assert_eq!(
        std::fs::read_to_string(repo.path().join("deps/two/lib.txt")).unwrap(),
        "one\n"
    );
}

#[test]
fn a_fresh_clone_initializes_and_updates_one_submodule_at_a_time() {
    let (_library, origin) = fixture();
    let clone = TestRepo::clone_of(&origin);
    clone.git(&["config", "--global", "protocol.file.allow", "always"]);
    let engine = open(&clone);
    assert!(
        oracle(&clone).iter().all(|(flag, _, _)| *flag == '-'),
        "a plain clone initializes nothing"
    );
    assert_eq!(listed(&engine), oracle(&clone));
    let before = engine.submodules().unwrap();
    assert_eq!(by_path(&before, "deps/two").checked_out, None);
    assert!(by_path(&before, "deps/two").recorded.is_some());

    // Init registers the URL and checks nothing out.
    engine.init_submodule("deps/my lib".into()).unwrap();
    assert!(
        clone
            .git(&["config", "--get", "submodule.deps/my lib.url"])
            .trim()
            .ends_with("repo"),
        "the URL from .gitmodules is registered"
    );
    assert!(oracle(&clone).iter().all(|(flag, _, _)| *flag == '-'));

    // Update clones and checks out that one; the other stays as it was.
    engine
        .update_submodules(
            &["deps/my lib".into()],
            engine.env(),
            &Interrupt::new(),
            |_| {},
        )
        .unwrap();

    assert_eq!(listed(&engine), oracle(&clone));
    let after = engine.submodules().unwrap();
    assert_eq!(
        by_path(&after, "deps/my lib").state,
        SubmoduleState::UpToDate
    );
    assert_eq!(
        by_path(&after, "deps/two").state,
        SubmoduleState::NotInitialized
    );
    assert!(clone.path().join("deps/my lib/lib.txt").exists());
    assert!(!clone.path().join("deps/two/lib.txt").exists());

    // Update also initializes a submodule that never was.
    engine
        .update_submodules(
            &["deps/two".into()],
            engine.env(),
            &Interrupt::new(),
            |_| {},
        )
        .unwrap();
    assert!(oracle(&clone).iter().all(|(flag, _, _)| *flag == ' '));
}

#[test]
fn sync_copies_a_changed_url_into_the_configuration() {
    let (_library, repo) = fixture();
    let engine = open(&repo);
    repo.git(&[
        "config",
        "--file",
        ".gitmodules",
        "submodule.deps/two.url",
        "https://example.invalid/moved.git",
    ]);
    let old = repo.git(&["config", "--get", "submodule.deps/two.url"]);

    engine.sync_submodule("deps/two".into()).unwrap();

    assert_ne!(
        repo.git(&["config", "--get", "submodule.deps/two.url"]),
        old
    );
    assert_eq!(
        repo.git(&["config", "--get", "submodule.deps/two.url"])
            .trim(),
        "https://example.invalid/moved.git"
    );
    assert_eq!(
        git_in(
            &repo.path().join("deps/two"),
            &["config", "--get", "remote.origin.url"]
        )
        .trim(),
        "https://example.invalid/moved.git",
        "the submodule's own origin follows"
    );
    assert_ne!(
        repo.git(&["config", "--get", "submodule.deps/my lib.url"])
            .trim(),
        "https://example.invalid/moved.git",
        "only the named submodule is synced"
    );
    assert_eq!(
        by_path(&engine.submodules().unwrap(), "deps/two").url,
        "https://example.invalid/moved.git"
    );
}

/// A submodule's URL comes from the repository, so whoever wrote `.gitmodules`
/// picks it. `ext::` runs a command; git refuses it unless told otherwise, and a user who
/// allowed every transport (`protocol.allow = always`) must still not run one by updating.
#[test]
fn update_never_runs_a_command_from_a_submodule_url() {
    let (_library, repo) = fixture();
    repo.git(&["config", "--global", "protocol.allow", "always"]);
    let marker_dir = tempfile::tempdir().unwrap();
    let marker = marker_dir.path().join("ran");
    let hostile = format!("ext::sh -c touch% {}", marker.display());
    // `deps/two` as a fresh clone would find it: not initialized, with the hostile URL.
    repo.git(&["submodule", "--quiet", "deinit", "-f", "deps/two"]);
    std::fs::remove_dir_all(repo.path().join(".git/modules/deps/two")).unwrap();
    repo.git(&[
        "config",
        "-f",
        ".gitmodules",
        "submodule.deps/two.url",
        &hostile,
    ]);
    // Without Lycoris' refusal, this user's configuration runs the command (the clone itself
    // then fails: `touch` speaks no git).
    repo.git_output(&["submodule", "--quiet", "update", "--init", "--", "deps/two"]);
    assert!(
        marker.exists(),
        "the fixture's URL runs a command in plain git"
    );
    std::fs::remove_file(&marker).unwrap();
    std::fs::remove_dir_all(repo.path().join(".git/modules/deps/two")).ok();
    repo.git(&["submodule", "--quiet", "deinit", "-f", "deps/two"]);

    let engine = open(&repo);
    let result = engine.update_submodules(
        &["deps/two".into()],
        engine.env(),
        &Interrupt::new(),
        |_| {},
    );

    assert!(result.is_err(), "the clone of the submodule is refused");
    assert!(!marker.exists(), "no command ran");
}

/// A gitlink `.gitmodules` does not declare, over a folder whose `.git` is no repository: git
/// would look further up and answer with this repository's own commit.
#[test]
fn an_empty_git_folder_is_not_a_submodule_checked_out_at_our_own_commit() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let head = repo.rev_parse("HEAD");
    repo.git(&[
        "update-index",
        "--add",
        "--cacheinfo",
        &format!("160000,{head},vendor/lib"),
    ]);
    let folder = repo.path().join("vendor/lib");
    std::fs::create_dir_all(folder.join(".git")).unwrap();

    let found = open(&repo).submodules().unwrap();
    let found = by_path(&found, "vendor/lib");
    assert_eq!(found.checked_out, None);
    assert_eq!(found.state, SubmoduleState::NotInitialized);

    // With a repository of its own there, that one's commit counts.
    std::fs::remove_dir(folder.join(".git")).unwrap();
    repo.git(&["clone", "-q", ".", "vendor/lib"]);
    let found = open(&repo).submodules().unwrap();
    assert_eq!(
        by_path(&found, "vendor/lib").state,
        SubmoduleState::UpToDate
    );
}
