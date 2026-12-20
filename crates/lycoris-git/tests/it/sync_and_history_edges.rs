//! Unusual repositories and destinations the reads and the clone must cope with: a
//! repository recorded in the index that `.gitmodules` does not declare, the cut end of a
//! shallow clone, and a clone destination below a file.

use std::fs;

use lycoris_git::{Interrupt, LogQuery, LogScope, Repository, RepositoryOptions};
use lycoris_testkit::TestRepo;

use crate::support::{env, open};

/// The repository's folder as text, for git's command line.
fn path(repo: &TestRepo) -> &str {
    repo.path().to_str().unwrap()
}

#[test]
fn submodules_are_listed_beside_an_embedded_repository_without_a_gitmodules_entry() {
    use lycoris_git::SubmoduleState;
    let lib = TestRepo::script("write lib.txt one\ncommit lib");
    let repo = TestRepo::script("write a.txt one\ncommit first");
    for at in ["deps/lib", "vendor/lib"] {
        repo.git(&[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            path(&lib),
            at,
        ]);
    }
    repo.git(&["commit", "-qm", "add two submodules"]);
    // A repository inside the working tree, added like a file: the index records a gitlink
    // that `.gitmodules` knows nothing about. It sorts between the two submodules.
    let embedded = repo.path().join("embedded");
    lycoris_testkit::git_in(repo.path(), &["init", "-q", "-b", "main", "embedded"]);
    lycoris_testkit::git_in(&embedded, &["commit", "-q", "--allow-empty", "-m", "inner"]);
    let inner = lycoris_testkit::git_in(&embedded, &["rev-parse", "HEAD"]);
    repo.git(&["add", "embedded"]);
    repo.git(&["commit", "-qm", "add a repository by accident"]);
    let status = repo.git_output(&["submodule", "status"]);
    assert!(
        !status.status.success(),
        "git itself gives up on the whole list at the gitlink it has no mapping for"
    );

    let submodules = open(&repo).submodules().unwrap();

    let seen: Vec<(String, String, SubmoduleState)> = submodules
        .iter()
        .map(|submodule| {
            (
                submodule.path.to_string(),
                submodule.name.to_string(),
                submodule.state,
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            (
                "deps/lib".to_owned(),
                "deps/lib".to_owned(),
                SubmoduleState::UpToDate
            ),
            (
                "embedded".to_owned(),
                String::new(),
                SubmoduleState::UpToDate
            ),
            (
                "vendor/lib".to_owned(),
                "vendor/lib".to_owned(),
                SubmoduleState::UpToDate
            ),
        ]
    );
    let checked_out = |at: &str| {
        submodules
            .iter()
            .find(|submodule| submodule.path == at)
            .and_then(|submodule| submodule.checked_out)
            .map(|oid| oid.to_string())
    };
    assert_eq!(checked_out("embedded").as_deref(), Some(inner.trim()));
    assert_eq!(checked_out("vendor/lib"), Some(lib.rev_parse("HEAD")));

    // A commit made inside it since: on another commit than the one recorded.
    lycoris_testkit::git_in(&embedded, &["commit", "-q", "--allow-empty", "-m", "more"]);
    let moved = open(&repo).submodules().unwrap();
    assert_eq!(moved[1].state, SubmoduleState::OutOfDate);
    assert_eq!(
        moved[1].recorded.map(|oid| oid.to_string()).as_deref(),
        Some(inner.trim())
    );
    // Deleted from the working tree: nothing is checked out there.
    fs::remove_dir_all(&embedded).unwrap();
    let gone = open(&repo).submodules().unwrap();
    assert_eq!(gone[1].state, SubmoduleState::NotInitialized);
    assert_eq!(gone[1].checked_out, None);
    assert_eq!(gone[0].state, SubmoduleState::UpToDate);
}

#[test]
fn the_oldest_commit_of_a_shallow_clone_shows_its_files_as_git_does() {
    use lycoris_git::{DiffRequest, DiffTarget};
    let origin = TestRepo::new_bare();
    let seed = TestRepo::script(
        "write a.txt one\ncommit first\nwrite a.txt two\ncommit second\n\
         write b.txt b\ncommit third\nwrite b.txt three\ncommit fourth",
    );
    seed.git(&["push", "-q", path(&origin), "main"]);
    let holder = TestRepo::new();
    let dest = holder.path().join("shallow");
    let url = format!("file://{}", path(&origin));
    lycoris_testkit::git_in(
        holder.path(),
        &["clone", "-q", "--depth", "2", &url, dest.to_str().unwrap()],
    );
    let options = RepositoryOptions {
        env: env(&holder),
        ..RepositoryOptions::default()
    };
    let repo = Repository::discover_with(&dest, options).unwrap();
    let query = LogQuery {
        scope: LogScope::Head,
        offset: 0,
        limit: 10,
    };
    let page = repo.log(&query, &Interrupt::new()).unwrap();
    let subjects: Vec<_> = page.commits.iter().map(|c| c.summary.to_string()).collect();
    assert_eq!(
        subjects,
        ["fourth", "third"],
        "the history is cut after two"
    );
    // "third" names a parent that was never downloaded.
    let boundary = page.commits[1].oid;
    let boundary_hex = boundary.to_string();
    let recorded = lycoris_testkit::git_in(&dest, &["cat-file", "-p", &boundary_hex]);
    assert!(recorded.contains("\nparent "), "{recorded}");

    // git shows it as a root commit: every file is added.
    let oracle = lycoris_testkit::git_in(
        &dest,
        &["show", "--format=", "--name-status", &boundary_hex],
    );
    assert_eq!(oracle, "A\ta.txt\nA\tb.txt\n");
    let files = repo.commit_files(boundary, &Interrupt::new()).unwrap();
    let listed: Vec<String> = files
        .iter()
        .map(|file| format!("{:?} {}", file.status, file.path()))
        .collect();
    assert_eq!(listed, ["Added a.txt", "Added b.txt"]);
    let counts = repo
        .commit_line_counts(boundary, &Interrupt::new())
        .unwrap();
    assert_eq!(counts.len(), 2);
    let diff = repo
        .diff(
            &DiffRequest::new(DiffTarget::Commit(boundary)),
            &Interrupt::new(),
        )
        .unwrap();
    assert_eq!(diff.files.len(), 2);
    assert_eq!(
        diff.files
            .iter()
            .map(|file| file.stats().added)
            .sum::<usize>(),
        2
    );
    assert_eq!(repo.first_parent(boundary).unwrap(), None);
    assert_eq!(
        repo.diff_base(boundary).unwrap().to_string(),
        "4b825dc642cb6eb9a060e54bf8d69288fbee4904",
        "a run of commits that starts there starts from the empty tree"
    );
    // The commit above it has its parent as ever.
    assert_eq!(
        repo.first_parent(page.commits[0].oid).unwrap(),
        Some(boundary)
    );
    let newest = repo
        .commit_files(page.commits[0].oid, &Interrupt::new())
        .unwrap();
    assert_eq!(newest.len(), 1);
}

#[test]
fn a_clone_below_a_file_names_the_file_in_the_way() {
    use lycoris_git::CloneError;
    let origin = TestRepo::new_bare();
    let seed = TestRepo::script("write a.txt one\ncommit first");
    seed.git(&["push", "-q", path(&origin), "main"]);
    let holder = TestRepo::new();
    let file = holder.path().join("notes.txt");
    fs::write(&file, "keep me").unwrap();
    let clone_into = |dest: &std::path::Path| {
        let options = RepositoryOptions {
            env: env(&holder),
            ..RepositoryOptions::default()
        };
        Repository::clone(
            path(&origin),
            dest,
            options,
            &env(&holder),
            |_| {},
            &Interrupt::new(),
        )
        .map(|repository| repository.work_dir().to_owned())
    };

    // Below a file there is no folder to clone into, and nothing "already exists" there.
    match clone_into(&file.join("project")) {
        Err(CloneError::Io { path, source }) => {
            assert_eq!(path, file, "the file in the way is named");
            assert_eq!(source.kind(), std::io::ErrorKind::NotADirectory);
        }
        other => panic!("expected the file in the way, got {other:?}"),
    }
    match clone_into(&file.join("deeper/project")) {
        Err(CloneError::Io { path, .. }) => assert_eq!(path, file),
        other => panic!("expected the file in the way, got {other:?}"),
    }
    // The file itself as the destination does exist, and is no empty folder.
    match clone_into(&file) {
        Err(CloneError::DestinationNotEmpty { path }) => assert_eq!(path, file),
        other => panic!("expected a destination in use, got {other:?}"),
    }
    assert_eq!(fs::read(&file).unwrap(), b"keep me");
}

/// A remote and its clone, after the remote renamed its default branch from `master` to
/// `main` and the clone fetched with `--prune`: `origin/master` is gone, `origin/main` is
/// there, and git left `origin/HEAD` pointing at `origin/master`. The clone still has its
/// local `master`, checked out.
fn default_branch_renamed_on_the_remote() -> (TestRepo, TestRepo) {
    let origin = TestRepo::new_bare();
    let seed = TestRepo::script("write a.txt one\ncommit first");
    seed.git(&["push", "-q", path(&origin), "main:master"]);
    lycoris_testkit::git_in(
        origin.path(),
        &["symbolic-ref", "HEAD", "refs/heads/master"],
    );
    let clone = TestRepo::clone_of(&origin);
    assert_eq!(
        clone
            .git(&["symbolic-ref", "refs/remotes/origin/HEAD"])
            .trim(),
        "refs/remotes/origin/master"
    );
    // It is renamed to `main` there. The next fetch prunes `origin/master` and git leaves
    // `origin/HEAD` pointing at it.
    lycoris_testkit::git_in(origin.path(), &["branch", "-m", "master", "main"]);
    lycoris_testkit::git_in(origin.path(), &["symbolic-ref", "HEAD", "refs/heads/main"]);
    clone.git(&["fetch", "-q", "--prune", "origin"]);
    assert_eq!(
        clone
            .git(&["symbolic-ref", "refs/remotes/origin/HEAD"])
            .trim(),
        "refs/remotes/origin/master",
        "git does not move the recorded HEAD"
    );
    let dangling = clone.git_output(&["rev-parse", "--verify", "--quiet", "origin/master"]);
    assert!(!dangling.status.success(), "the old name is gone");
    (origin, clone)
}

#[test]
fn a_renamed_default_branch_is_still_the_default_after_the_old_name_was_pruned() {
    let (_origin, clone) = default_branch_renamed_on_the_remote();
    clone.git(&["switch", "-q", "-c", "feature", "origin/main"]);
    clone.run("write f.txt feature\ncommit feature work");

    let plan = open(&clone).push_plan("feature").unwrap().unwrap();

    assert_eq!(
        (plan.route.remote.as_str(), plan.route.destination.as_str()),
        ("origin", "main")
    );
    assert_eq!(
        plan.default_branch.as_deref(),
        Some("main"),
        "a HEAD that names a branch the remote no longer has says nothing"
    );
    assert!(
        plan.renames_onto_default(),
        "so pushing feature onto main is still the push that asks first"
    );
}

#[test]
fn the_default_branch_is_not_the_old_name_the_remote_renamed_away_from() {
    use lycoris_git::DefaultBranch;
    let (_origin, clone) = default_branch_renamed_on_the_remote();
    // The new default branch is checked out beside the old local `master`. They are the
    // same commit, so `main` counts as merged into `master`: were `master` the default,
    // cleaning up merged branches would offer to delete `main`.
    clone.git(&["switch", "-q", "-c", "main", "origin/main"]);

    assert_eq!(
        open(&clone).default_branch().unwrap(),
        Some(DefaultBranch {
            name: "main".into(),
            full_name: "refs/heads/main".into(),
        }),
        "a recorded HEAD whose branch is gone from the remote says nothing"
    );
}

#[test]
fn amending_the_oldest_commit_of_a_shallow_clone_is_refused_and_changes_nothing() {
    let origin = TestRepo::new_bare();
    let seed = TestRepo::script(
        "write a.txt one\ncommit first\nwrite a.txt two\ncommit second\n\
         write b.txt b\ncommit third\nwrite b.txt three\ncommit fourth",
    );
    seed.git(&["push", "-q", path(&origin), "main"]);
    let holder = TestRepo::new();
    let dest = holder.path().join("shallow");
    let url = format!("file://{}", path(&origin));
    lycoris_testkit::git_in(
        holder.path(),
        &["clone", "-q", "--depth", "2", &url, dest.to_str().unwrap()],
    );
    let options = RepositoryOptions {
        env: env(&holder),
        ..RepositoryOptions::default()
    };
    let repo = Repository::discover_with(&dest, options).unwrap();
    let head = lycoris_testkit::git_in(&dest, &["rev-parse", "HEAD"]);
    let boundary = lycoris_testkit::git_in(&dest, &["rev-parse", "HEAD~1"]);
    fs::write(dest.join("a.txt"), "amended\n").unwrap();
    lycoris_testkit::git_in(&dest, &["add", "a.txt"]);

    let scratch = holder.home().join("amend-scratch");
    fs::create_dir_all(&scratch).unwrap();
    let target = boundary.trim().parse().unwrap();
    let refused = repo.amend_older(target, &scratch);
    assert!(refused.is_err(), "{refused:?}");

    // Nothing moved: HEAD, the history below it and the staged change are as they were.
    assert_eq!(lycoris_testkit::git_in(&dest, &["rev-parse", "HEAD"]), head);
    let recorded = lycoris_testkit::git_in(&dest, &["cat-file", "-p", boundary.trim()]);
    assert!(recorded.contains("\nparent "), "{recorded}");
    assert_eq!(
        lycoris_testkit::git_in(&dest, &["diff", "--cached", "--name-only"]),
        "a.txt\n"
    );
}
