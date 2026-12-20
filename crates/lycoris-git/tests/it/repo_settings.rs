//! What repository settings read and write in git: re-pointing and removing a
//! remote, checking that a URL answers, and where a configuration value comes from.

use lycoris_git::{ConfigOriginScope, Interrupt, RemoteCheck};
use lycoris_testkit::TestRepo;

use crate::support::open;

/// `git remote -v`, the oracle.
fn remotes(repo: &TestRepo) -> String {
    repo.git(&["remote", "-v"])
}

#[test]
fn set_url_and_remove_match_git_remote() {
    let repo = TestRepo::script(
        "write a.txt one
         commit first
         git remote add origin https://github.com/octocat/hello.git
         git remote add fork https://github.com/me/hello.git
         git config remote.fork.pushurl git@github.com:me/hello.git
         git config branch.main.remote fork
         git config branch.main.merge refs/heads/main",
    );
    let engine = open(&repo);

    engine
        .set_remote_url("fork", "https://github.com/me/renamed.git")
        .unwrap();

    assert_eq!(
        remotes(&repo),
        "fork\thttps://github.com/me/renamed.git (fetch)\n\
         fork\tgit@github.com:me/hello.git (push)\n\
         origin\thttps://github.com/octocat/hello.git (fetch)\n\
         origin\thttps://github.com/octocat/hello.git (push)\n",
        "the fetch URL moved; the separate push URL is kept"
    );
    assert_eq!(
        engine.remotes().unwrap()[0].fetch_url,
        "https://github.com/me/renamed.git"
    );

    engine.remove_remote("fork").unwrap();

    assert_eq!(
        remotes(&repo),
        "origin\thttps://github.com/octocat/hello.git (fetch)\n\
         origin\thttps://github.com/octocat/hello.git (push)\n"
    );
    assert!(
        !repo
            .git_output(&["config", "--get", "branch.main.remote"])
            .status
            .success(),
        "the branch no longer names the removed remote as its upstream"
    );
    assert_eq!(repo.git(&["log", "--format=%s"]), "first\n", "commits stay");

    // Unknown remotes are errors and change nothing.
    let before = remotes(&repo);
    assert!(
        engine
            .set_remote_url("nope", "https://x.invalid/a.git")
            .is_err()
    );
    assert!(engine.remove_remote("nope").is_err());
    assert_eq!(remotes(&repo), before);
}

#[test]
fn a_url_that_looks_like_an_option_stays_a_url() {
    let repo = TestRepo::script(
        "write a.txt one\ncommit first\ngit remote add origin https://github.com/o/r.git",
    );
    let engine = open(&repo);

    engine.set_remote_url("origin", "--push").unwrap();

    assert_eq!(
        repo.git(&["config", "--get", "remote.origin.url"]).trim(),
        "--push"
    );
}

#[test]
fn a_url_is_checked_by_asking_it_for_its_branches() {
    let origin = TestRepo::script("write a.txt one\ncommit first");
    let repo = TestRepo::script("write b.txt one\ncommit first");
    let engine = open(&repo);
    let missing = origin.path().join("no-such-repository");

    let reachable = engine
        .check_remote_url(
            origin.path().to_str().unwrap(),
            engine.env(),
            &Interrupt::new(),
        )
        .unwrap();
    let unreachable = engine
        .check_remote_url(missing.to_str().unwrap(), engine.env(), &Interrupt::new())
        .unwrap();

    assert_eq!(reachable, RemoteCheck::Reachable);
    let RemoteCheck::Unreachable { message } = unreachable else {
        panic!("{unreachable:?}");
    };
    assert!(
        message
            .to_string()
            .ends_with("does not appear to be a git repository"),
        "{message}"
    );
    assert_eq!(remotes(&repo), "", "checking adds no remote");
}

#[test]
fn a_cancelled_check_is_cancelled_not_unreachable() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let engine = open(&repo);
    let interrupt = Interrupt::new();
    interrupt.interrupt();

    let result = engine.check_remote_url("https://example.invalid/x.git", engine.env(), &interrupt);

    assert!(
        matches!(result, Err(lycoris_git::GitError::Cancelled { .. })),
        "{result:?}"
    );
}

#[test]
fn a_value_is_reported_with_the_file_that_sets_it() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    repo.git(&["config", "--global", "user.name", "Global Name"]);
    repo.git(&["config", "--global", "user.email", "global@example.com"]);
    repo.git(&["config", "--local", "user.email", "local@example.com"]);
    let engine = open(&repo);

    let name = engine.config_origin("user.name").unwrap().unwrap();
    let email = engine.config_origin("user.email").unwrap().unwrap();

    assert_eq!(
        (name.value.as_str(), name.scope),
        ("Global Name", ConfigOriginScope::Global)
    );
    assert_eq!(name.file.as_deref(), Some(&*repo.home().join(".gitconfig")));
    assert_eq!(
        (email.value.as_str(), email.scope),
        ("local@example.com", ConfigOriginScope::Local),
        "the repository's value wins"
    );
    assert_eq!(
        email.file.as_deref(),
        Some(&*repo.path().join(".git/config")),
        "an absolute path"
    );
    assert_eq!(engine.config_origin("user.signingkey").unwrap(), None);
    // git agrees, line for line.
    let oracle = repo.git(&["config", "--show-origin", "--get", "user.email"]);
    assert_eq!(oracle, "file:.git/config\tlocal@example.com\n");
}
