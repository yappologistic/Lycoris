//! Cloning from local bare remotes: progress, the destination checks, and cleaning up after a
//! failed or cancelled clone.

use std::fmt::Write as _;
use std::fs;

use lycoris_git::{CloneError, CloneOptions, Interrupt, Progress, Repository, RepositoryOptions};
use lycoris_testkit::{TestRepo, git_in};

use crate::support::env;

/// A bare remote with a few commits on `main`.
fn origin() -> TestRepo {
    let origin = TestRepo::new_bare();
    let seed = TestRepo::script(
        "write a.txt one
         commit first
         write b.txt two
         commit second",
    );
    seed.git(&["push", "-q", origin.path().to_str().unwrap(), "main"]);
    origin
}

fn url(repo: &TestRepo) -> String {
    // A file:// URL makes git use the pack protocol (with progress) rather than copying.
    format!("file://{}", repo.path().display())
}

fn options(repo: &TestRepo) -> RepositoryOptions {
    RepositoryOptions {
        env: env(repo),
        ..RepositoryOptions::default()
    }
}

#[test]
fn a_clone_opens_the_new_repository_and_reports_progress() {
    let origin = origin();
    let scratch = tempfile::tempdir().unwrap();
    let dest = scratch.path().join("nested").join("hello");
    let mut progress: Vec<Progress> = Vec::new();

    let repo = Repository::clone(
        &url(&origin),
        &dest,
        options(&origin),
        &env(&origin),
        |event| progress.push(event),
        &Interrupt::new(),
    )
    .unwrap();

    assert_eq!(
        repo.head().unwrap().oid().unwrap().to_string(),
        origin.rev_parse("main")
    );
    assert_eq!(fs::read(dest.join("b.txt")).unwrap(), b"two\n");
    let remotes = repo.remotes().unwrap();
    assert_eq!(remotes.len(), 1);
    assert_eq!(remotes[0].name, "origin");
    assert!(
        progress
            .iter()
            .any(|event| event.phase == "Receiving objects" && event.finished),
        "git's progress reaches the callback: {progress:?}"
    );
}

#[test]
fn an_existing_empty_folder_is_a_valid_destination() {
    let origin = origin();
    let dest = tempfile::tempdir().unwrap();
    let repo = Repository::clone(
        &url(&origin),
        dest.path(),
        options(&origin),
        &env(&origin),
        |_| {},
        &Interrupt::new(),
    )
    .unwrap();
    assert!(repo.head().unwrap().oid().is_some());
}

#[test]
fn a_folder_with_files_is_refused_before_anything_runs() {
    let origin = origin();
    let dest = tempfile::tempdir().unwrap();
    fs::write(dest.path().join("notes.txt"), "mine").unwrap();
    let error = Repository::clone(
        &url(&origin),
        dest.path(),
        options(&origin),
        &env(&origin),
        |_| {},
        &Interrupt::new(),
    )
    .unwrap_err();
    assert!(
        matches!(error, CloneError::DestinationNotEmpty { .. }),
        "{error:?}"
    );
    assert_eq!(fs::read(dest.path().join("notes.txt")).unwrap(), b"mine");
    assert_eq!(fs::read_dir(dest.path()).unwrap().count(), 1);
}

#[test]
fn a_file_in_place_of_the_folder_is_refused() {
    let origin = origin();
    let scratch = tempfile::tempdir().unwrap();
    let dest = scratch.path().join("taken");
    fs::write(&dest, "a file").unwrap();
    let error = Repository::clone(
        &url(&origin),
        &dest,
        options(&origin),
        &env(&origin),
        |_| {},
        &Interrupt::new(),
    )
    .unwrap_err();
    assert!(
        matches!(error, CloneError::DestinationNotEmpty { .. }),
        "{error:?}"
    );
}

#[test]
fn a_missing_repository_is_not_found_and_leaves_nothing_behind() {
    let origin = origin();
    let scratch = tempfile::tempdir().unwrap();
    let dest = scratch.path().join("hello");
    let missing = format!("file://{}/missing.git", scratch.path().display());
    let error = Repository::clone(
        &missing,
        &dest,
        options(&origin),
        &env(&origin),
        |_| {},
        &Interrupt::new(),
    )
    .unwrap_err();
    assert!(matches!(error, CloneError::NotFound { .. }), "{error:?}");
    assert!(!dest.exists(), "the folder the clone created is gone");
}

#[test]
fn a_cancelled_clone_removes_what_it_created() {
    let origin = origin();
    let scratch = tempfile::tempdir().unwrap();
    let dest = scratch.path().join("hello");
    let interrupt = Interrupt::new();
    let cancel = interrupt.clone();
    // Cancel as soon as git reports its first progress: the clone is under way by then.
    let error = Repository::clone(
        &url(&origin),
        &dest,
        options(&origin),
        &env(&origin),
        move |_| cancel.interrupt(),
        &interrupt,
    )
    .unwrap_err();
    assert!(matches!(error, CloneError::Cancelled), "{error:?}");
    assert!(!dest.exists(), "the partial clone was removed");
}

#[test]
fn a_cancelled_clone_into_an_existing_folder_empties_it_but_keeps_it() {
    let origin = origin();
    let dest = tempfile::tempdir().unwrap();
    let interrupt = Interrupt::new();
    interrupt.interrupt();
    let error = Repository::clone(
        &url(&origin),
        dest.path(),
        options(&origin),
        &env(&origin),
        |_| {},
        &interrupt,
    )
    .unwrap_err();
    assert!(matches!(error, CloneError::Cancelled), "{error:?}");
    assert!(dest.path().is_dir());
    assert_eq!(fs::read_dir(dest.path()).unwrap().count(), 0);
}

#[test]
fn a_cancelled_clone_removes_the_parent_folders_it_created_and_no_others() {
    let origin = origin();
    let scratch = tempfile::tempdir().unwrap();
    let existing = scratch.path().join("code");
    fs::create_dir(&existing).unwrap();
    let dest = existing.join("work/github/hello");
    let interrupt = Interrupt::new();
    interrupt.interrupt();
    let error = Repository::clone(
        &url(&origin),
        &dest,
        options(&origin),
        &env(&origin),
        |_| {},
        &interrupt,
    )
    .unwrap_err();
    assert!(matches!(error, CloneError::Cancelled), "{error:?}");
    assert!(
        !existing.join("work").exists(),
        "`work/github/` was made for the clone and is gone"
    );
    assert!(existing.is_dir(), "the folder that was there stays");
}

#[test]
fn a_failed_clone_keeps_a_created_parent_that_gained_other_files() {
    let origin = origin();
    let scratch = tempfile::tempdir().unwrap();
    let parent = scratch.path().join("new/inner");
    let dest = parent.join("hello");
    let interrupt = Interrupt::new();
    let cancel = interrupt.clone();
    let sibling = scratch.path().join("new/notes.txt");
    let error = Repository::clone(
        &url(&origin),
        &dest,
        options(&origin),
        &env(&origin),
        // Another program writes next to the clone while it runs.
        move |_| {
            fs::write(&sibling, "mine").ok();
            cancel.interrupt();
        },
        &interrupt,
    )
    .unwrap_err();
    assert!(matches!(error, CloneError::Cancelled), "{error:?}");
    assert!(!parent.exists(), "the empty created folder is gone");
    assert_eq!(
        fs::read(scratch.path().join("new/notes.txt")).unwrap(),
        b"mine",
        "a created folder that is no longer empty stays, with its file"
    );
}

/// A bare remote whose `main` holds the submodule `lib` (another bare remote) and which also
/// has a branch `feature`. Returns the remote and the submodule's remote, which must outlive
/// the clone.
fn origin_with_submodule_and_branch() -> (TestRepo, TestRepo) {
    let library = TestRepo::new_bare();
    let library_seed = TestRepo::script("write lib.txt library\ncommit library");
    library_seed.git(&["push", "-q", library.path().to_str().unwrap(), "main"]);

    let origin = TestRepo::new_bare();
    let seed = TestRepo::script(
        "write a.txt one
         commit first
         branch feature
         switch feature
         write f.txt feature
         commit on feature
         switch main",
    );
    seed.git(&[
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "add",
        "-q",
        &url(&library),
        "lib",
    ]);
    seed.git(&["commit", "-qm", "add the library"]);
    seed.git(&[
        "push",
        "-q",
        origin.path().to_str().unwrap(),
        "main",
        "feature",
    ]);
    (origin, library)
}

/// The clone environment, allowing `file://` submodules (git refuses them by default).
fn net_allowing_file_submodules(repo: &TestRepo) -> lycoris_git::GitEnv {
    env(repo).with_config("protocol.file.allow", "always")
}

/// `git submodule status` in `dir`: its first column is `-` for an uninitialized submodule
/// and a space for one checked out at the recorded commit.
fn submodule_status(dir: &std::path::Path) -> String {
    git_in(dir, &["submodule", "status"])
}

fn show_current(dir: &std::path::Path) -> String {
    git_in(dir, &["branch", "--show-current"]).trim().to_owned()
}

#[test]
fn clone_with_checks_out_the_chosen_branch() {
    let (origin, _library) = origin_with_submodule_and_branch();
    let scratch = tempfile::tempdir().unwrap();
    let dest = scratch.path().join("on-feature");

    let repo = Repository::clone_with(
        &url(&origin),
        &dest,
        options(&origin),
        &CloneOptions {
            branch: Some("feature".to_owned()),
            recurse_submodules: false,
            ..CloneOptions::default()
        },
        &env(&origin),
        |_| {},
        &Interrupt::new(),
    )
    .unwrap();

    assert_eq!(show_current(&dest), "feature");
    assert_eq!(
        repo.head().unwrap().oid().unwrap().to_string(),
        origin.rev_parse("feature")
    );
    assert!(dest.join("f.txt").exists());
}

#[test]
fn clone_with_submodules_initializes_them_and_the_default_does_not() {
    let (origin, _library) = origin_with_submodule_and_branch();
    let scratch = tempfile::tempdir().unwrap();
    let with = scratch.path().join("with");
    let without = scratch.path().join("without");
    let net = net_allowing_file_submodules(&origin);

    Repository::clone_with(
        &url(&origin),
        &with,
        options(&origin),
        &CloneOptions {
            recurse_submodules: true,
            ..CloneOptions::default()
        },
        &net,
        |_| {},
        &Interrupt::new(),
    )
    .unwrap();
    Repository::clone(
        &url(&origin),
        &without,
        options(&origin),
        &net,
        |_| {},
        &Interrupt::new(),
    )
    .unwrap();

    assert_eq!(show_current(&with), "main");
    let initialized = submodule_status(&with);
    assert!(initialized.starts_with(' '), "{initialized:?}");
    assert!(initialized.contains(" lib"), "{initialized:?}");
    assert_eq!(fs::read(with.join("lib/lib.txt")).unwrap(), b"library\n");
    let uninitialized = submodule_status(&without);
    assert!(uninitialized.starts_with('-'), "{uninitialized:?}");
}

#[test]
fn clone_with_an_unknown_branch_fails_and_cleans_up() {
    let (origin, _library) = origin_with_submodule_and_branch();
    let scratch = tempfile::tempdir().unwrap();
    let dest = scratch.path().join("missing-branch");

    let error = Repository::clone_with(
        &url(&origin),
        &dest,
        options(&origin),
        &CloneOptions {
            branch: Some("no-such-branch".to_owned()),
            recurse_submodules: false,
            ..CloneOptions::default()
        },
        &env(&origin),
        |_| {},
        &Interrupt::new(),
    )
    .unwrap_err();

    assert!(
        matches!(&error, CloneError::Git(source) if source.to_string().contains("no-such-branch")),
        "{error:?}"
    );
    assert!(!dest.exists());
}

/// The commit-graph file of the repository at `dir`, if git wrote one.
fn commit_graph(dir: &std::path::Path) -> Option<Vec<u8>> {
    fs::read(dir.join(".git/objects/info/commit-graph")).ok()
}

/// Options whose git reports progress at once: it waits two seconds by default, and the
/// commit-graph runs in the opened repository's environment, not the clone's.
fn prompt_progress(repo: &TestRepo) -> RepositoryOptions {
    RepositoryOptions {
        env: env(repo).with_var("GIT_PROGRESS_DELAY", "0"),
        ..RepositoryOptions::default()
    }
}

fn local_config(dir: &std::path::Path, key: &str) -> String {
    git_in(dir, &["config", "--local", "--default=", "--get", key])
        .trim()
        .to_owned()
}

#[test]
fn a_plain_clone_writes_no_commit_graph() {
    let origin = origin();
    let scratch = tempfile::tempdir().unwrap();
    let dest = scratch.path().join("plain");
    Repository::clone(
        &url(&origin),
        &dest,
        options(&origin),
        &env(&origin),
        |_| {},
        &Interrupt::new(),
    )
    .unwrap();

    assert!(commit_graph(&dest).is_none());
    assert_eq!(local_config(&dest, "fetch.writeCommitGraph"), "");
}

#[test]
fn a_clone_asked_for_a_commit_graph_writes_one_that_fetches_keep_current() {
    let origin = origin();
    let scratch = tempfile::tempdir().unwrap();
    let dest = scratch.path().join("graph");
    let mut phases: Vec<String> = Vec::new();
    Repository::clone_with(
        &url(&origin),
        &dest,
        prompt_progress(&origin),
        &CloneOptions {
            write_commit_graph: true,
            ..CloneOptions::default()
        },
        &env(&origin),
        |event| phases.push(event.phase),
        &Interrupt::new(),
    )
    .unwrap();

    // git checks the file against the object database; the chunk table names the
    // changed-path Bloom filter chunks (index and data).
    git_in(&dest, &["commit-graph", "verify"]);
    let graph = commit_graph(&dest).expect("the clone has a commit-graph");
    for chunk in [b"BIDX", b"BDAT"] {
        assert!(
            graph.windows(4).any(|window| window == chunk),
            "the graph has the {} chunk",
            String::from_utf8_lossy(chunk)
        );
    }
    assert!(
        phases.iter().any(|phase| phase.contains("Bloom filters")),
        "the graph's progress reaches the callback: {phases:?}"
    );
    // Only the clone's own configuration changed.
    assert_eq!(local_config(&dest, "fetch.writeCommitGraph"), "true");
    let global = fs::read_to_string(origin.home().join(".gitconfig")).unwrap_or_default();
    assert!(
        !global.to_lowercase().contains("writecommitgraph"),
        "{global}"
    );

    // A fetch that downloads commits extends the graph with a new layer.
    let seed = TestRepo::script("write c.txt three\ncommit third");
    seed.git(&["push", "-qf", origin.path().to_str().unwrap(), "main:main"]);
    git_in(&dest, &["fetch", "-q"]);
    assert!(
        dest.join(".git/objects/info/commit-graphs/commit-graph-chain")
            .exists(),
        "the fetch wrote a commit-graph layer"
    );
    git_in(&dest, &["commit-graph", "verify"]);
}

/// A bare remote whose `main` has `commits` commits, each changing one of 100 files: enough
/// for git to spend a few hundred milliseconds on the commit-graph and its Bloom filters.
fn long_history(commits: usize) -> TestRepo {
    let origin = TestRepo::new_bare();
    let mut stream = String::new();
    for i in 1..=commits {
        let from = if i > 1 {
            format!("from :{}\n", i - 1)
        } else {
            String::new()
        };
        let _ = write!(
            stream,
            "commit refs/heads/main\nmark :{i}\ncommitter T <t@t.invalid> {} +0000\ndata 1\nc\n{from}M 100644 inline dir{}/file\ndata 2\n{}\n\n",
            1_700_000_000 + i,
            i % 100,
            i % 10
        );
    }
    origin.git_with_stdin(&["fast-import", "--quiet"], stream.as_bytes());
    origin
}

#[test]
fn a_cancel_while_the_commit_graph_is_written_cancels_the_clone() {
    let origin = long_history(5_000);
    let scratch = tempfile::tempdir().unwrap();
    let dest = scratch.path().join("graph");
    let interrupt = Interrupt::new();
    let cancel = interrupt.clone();
    // The first graph phase arrives while git still has the whole graph ahead of it, far
    // longer than the runner takes to notice the interrupt.
    let error = Repository::clone_with(
        &url(&origin),
        &dest,
        prompt_progress(&origin),
        &CloneOptions {
            write_commit_graph: true,
            ..CloneOptions::default()
        },
        &env(&origin),
        move |event| {
            if event.phase.contains("commit graph") {
                cancel.interrupt();
            }
        },
        &interrupt,
    )
    .unwrap_err();

    assert!(matches!(error, CloneError::Cancelled), "{error:?}");
    assert!(!dest.exists(), "the clone was removed");
}

#[test]
fn a_commit_graph_that_cannot_be_written_leaves_a_working_clone() {
    let origin = origin();
    let scratch = tempfile::tempdir().unwrap();
    let dest = scratch.path().join("locked");
    // Another git holding the graph's lock makes the write fail; the clone itself never
    // takes that lock.
    let lock = dest.join(".git/objects/info/commit-graph.lock");
    let repo = Repository::clone_with(
        &url(&origin),
        &dest,
        options(&origin),
        &CloneOptions {
            write_commit_graph: true,
            ..CloneOptions::default()
        },
        &env(&origin),
        |_| {
            if !lock.exists() && lock.parent().is_some_and(std::path::Path::exists) {
                fs::write(&lock, b"").unwrap();
            }
        },
        &Interrupt::new(),
    )
    .unwrap();

    assert!(lock.exists(), "the lock was taken during the clone");
    assert_eq!(
        repo.head().unwrap().oid().unwrap().to_string(),
        origin.rev_parse("main")
    );
    assert!(commit_graph(&dest).is_none());
    assert_eq!(
        local_config(&dest, "fetch.writeCommitGraph"),
        "",
        "fetches are left as they were"
    );
}

#[test]
fn enabling_the_commit_graph_after_a_cancel_changes_nothing() {
    let origin = origin();
    let scratch = tempfile::tempdir().unwrap();
    let dest = scratch.path().join("plain");
    let repo = Repository::clone(
        &url(&origin),
        &dest,
        options(&origin),
        &env(&origin),
        |_| {},
        &Interrupt::new(),
    )
    .unwrap();
    let interrupt = Interrupt::new();
    interrupt.interrupt();

    let error = repo.enable_commit_graph(|_| {}, &interrupt).unwrap_err();

    assert!(
        matches!(error, lycoris_git::GitError::Cancelled { .. }),
        "{error:?}"
    );
    assert!(commit_graph(&dest).is_none());
    assert_eq!(local_config(&dest, "fetch.writeCommitGraph"), "");
}

/// A URL to clone may be pasted from anywhere. `ext::` runs a command; however
/// the user's configuration allows transports, a clone never runs one.
#[test]
fn a_clone_never_runs_a_command_from_its_url() {
    let origin = origin();
    origin.git(&["config", "--global", "protocol.allow", "always"]);
    let marker_dir = tempfile::tempdir().unwrap();
    let marker = marker_dir.path().join("ran");
    let hostile = format!("ext::sh -c touch% {}", marker.display());
    let dest = tempfile::tempdir().unwrap();

    let result = Repository::clone(
        &hostile,
        &dest.path().join("x"),
        options(&origin),
        &env(&origin),
        |_| {},
        &Interrupt::new(),
    );

    assert!(result.is_err(), "the clone is refused");
    assert!(!marker.exists(), "no command ran");
}

#[test]
fn a_leading_tilde_in_a_local_url_or_the_destination_is_the_home_folder() {
    let origin = origin();
    let home = tempfile::tempdir().unwrap();
    let remote = home.path().join("src").join("origin.git");
    origin.git(&["clone", "-q", "--bare", ".", remote.to_str().unwrap()]);
    let net = env(&origin).with_var("HOME", home.path());

    assert!(lycoris_git::remote_has_branches("~/src/origin.git", &net, &Interrupt::new()).unwrap());
    let repo = Repository::clone(
        "~/src/origin.git",
        std::path::Path::new("~/work/hello"),
        options(&origin),
        &net,
        |_| {},
        &Interrupt::new(),
    )
    .unwrap();

    let dest = home.path().join("work").join("hello");
    assert_eq!(fs::read(dest.join("b.txt")).unwrap(), b"two\n");
    assert_eq!(
        repo.head().unwrap().oid().unwrap().to_string(),
        origin.rev_parse("main")
    );
    // git records the expanded path, so later fetches work from any folder.
    assert_eq!(
        git_in(&dest, &["remote", "get-url", "origin"]).trim(),
        remote.to_str().unwrap()
    );
    // No literal `~` folder was made anywhere.
    assert!(!std::path::Path::new("~").exists());
}
