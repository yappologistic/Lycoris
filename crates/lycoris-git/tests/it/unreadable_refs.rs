//! Refs that cannot be read: a zero-length ref file, as a crash or power loss
//! during a ref update leaves it, and a ref naming an object the repository does not have.
//!
//! git lists the other refs and warns ("ignoring broken ref"); the engine must do the same
//! and say which refs it left out, never fail the whole listing. git is the oracle for what
//! remains.

use lycoris_git::{
    BranchKind, Change, Head, HiddenRefs, Interrupt, LogQuery, LogScope, Repository,
    RepositoryOptions, UpstreamState,
};
use lycoris_testkit::TestRepo;

use crate::support::{env, open};

/// An object id no fixture contains.
const MISSING: &str = "1111111111111111111111111111111111111111";

/// A clone with local branches `main` (current) and `feature` (tracking `origin/feature`),
/// remote-tracking `origin/main` and `origin/feature`, and tags `light` and `v1.0`.
fn fixture() -> (TestRepo, TestRepo) {
    let origin = TestRepo::script(
        "
        write a.txt one
        commit first
        branch feature
        ",
    );
    let clone = TestRepo::clone_of(&origin);
    clone.run(
        "
        git branch -q --track feature origin/feature
        write b.txt two
        commit second
        tag light
        ",
    );
    clone.git(&["tag", "-a", "-m", "Release one", "v1.0"]);
    (origin, clone)
}

/// The ref names `git for-each-ref` lists under `prefixes`, and the refs it says it ignored.
fn git_refs(repo: &TestRepo, prefixes: &[&str]) -> (Vec<String>, Vec<String>) {
    let mut args = vec!["for-each-ref", "--format=%(refname)%00%(symref)"];
    args.extend_from_slice(prefixes);
    let output = repo.git_output(&args);
    assert!(output.status.success(), "{output:?}");
    let listed = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let (name, symref) = line.split_once('\0')?;
            // Symbolic refs (origin/HEAD) are not branches.
            symref.is_empty().then(|| name.to_owned())
        })
        .collect();
    let ignored = String::from_utf8_lossy(&output.stderr)
        .lines()
        .filter_map(|line| line.strip_prefix("warning: ignoring broken ref "))
        .map(str::to_owned)
        .collect();
    (listed, ignored)
}

fn branch_names(repository: &Repository) -> (Vec<String>, Vec<String>) {
    let listed = repository.list_branches().unwrap();
    let names = listed
        .items
        .iter()
        .map(|branch| branch.full_name.to_string())
        .collect();
    let unreadable = listed
        .unreadable
        .iter()
        .map(|broken| {
            assert!(!broken.reason.is_empty(), "{broken:?}");
            broken.name.to_string()
        })
        .collect();
    (names, unreadable)
}

fn tag_names(repository: &Repository) -> (Vec<String>, Vec<String>) {
    let listed = repository.list_tags().unwrap();
    let names = listed
        .items
        .iter()
        .map(|tag| format!("refs/tags/{}", tag.name))
        .collect();
    let unreadable = listed
        .unreadable
        .iter()
        .map(|broken| {
            assert!(!broken.reason.is_empty(), "{broken:?}");
            broken.name.to_string()
        })
        .collect();
    (names, unreadable)
}

/// History still reads and decorates: the walk over every ref starts and labels its rows.
fn history_reads(repository: &Repository) -> usize {
    repository.log_refs().unwrap();
    let query = LogQuery {
        scope: LogScope::All,
        offset: 0,
        limit: 50,
    };
    repository
        .log(&query, &Interrupt::new())
        .unwrap()
        .commits
        .len()
}

/// Reproduction 1: an empty `refs/heads/x`. The other branches are listed exactly as
/// git lists them, the empty one is named as unreadable, and `HEAD`, history and tags read.
#[test]
fn an_empty_local_branch_file_is_left_out_and_named() {
    let (_origin, repo) = fixture();
    repo.write(".git/refs/heads/x", "");
    let (expected, ignored) = git_refs(&repo, &["refs/heads", "refs/remotes"]);
    assert_eq!(ignored, ["refs/heads/x"], "git ignores it too");

    let repository = open(&repo);
    let (names, unreadable) = branch_names(&repository);
    assert_eq!(names, expected);
    assert_eq!(unreadable, ["refs/heads/x"]);
    assert_eq!(
        repository.branches().unwrap().len(),
        expected.len(),
        "the plain listing leaves it out as well"
    );
    assert!(matches!(repository.head().unwrap(), Head::Branch { name, .. } if name == "main"));
    assert_eq!(history_reads(&repository), 2);
    assert_eq!(tag_names(&repository).1, Vec::<String>::new());
}

/// Reproduction 2: `refs/heads/dangling` names a missing object. git cannot show a
/// commit for it either (`git log --all` is fatal), so it is left out and named.
#[test]
fn a_branch_naming_a_missing_object_is_left_out_and_named() {
    let (_origin, repo) = fixture();
    repo.write(".git/refs/heads/dangling", format!("{MISSING}\n"));
    let (mut expected, ignored) = git_refs(&repo, &["refs/heads", "refs/remotes"]);
    assert!(ignored.is_empty(), "git lists the name of a dangling ref");
    expected.retain(|name| name != "refs/heads/dangling");

    let repository = open(&repo);
    let (names, unreadable) = branch_names(&repository);
    assert_eq!(names, expected);
    assert_eq!(unreadable, ["refs/heads/dangling"]);
    assert!(repository.head().is_ok());
    assert_eq!(history_reads(&repository), 2);
}

/// Reproduction 3: an empty `refs/remotes/origin/feature`. It is left out and named,
/// and the local branch tracking it shows its upstream as gone instead of failing the list.
#[test]
fn an_empty_remote_tracking_branch_file_is_left_out_and_its_follower_shows_it_gone() {
    let (_origin, repo) = fixture();
    repo.write(".git/refs/remotes/origin/feature", "");
    let (expected, ignored) = git_refs(&repo, &["refs/heads", "refs/remotes"]);
    assert_eq!(ignored, ["refs/remotes/origin/feature"]);

    let repository = open(&repo);
    let (names, unreadable) = branch_names(&repository);
    assert_eq!(names, expected);
    assert_eq!(unreadable, ["refs/remotes/origin/feature"]);
    let branches = repository.branches().unwrap();
    let feature = branches
        .iter()
        .find(|branch| branch.kind == BranchKind::Local && branch.name == "feature")
        .unwrap();
    let upstream = feature.upstream.as_ref().unwrap();
    assert_eq!(upstream.full_name, "refs/remotes/origin/feature");
    assert_eq!(upstream.state, UpstreamState::Gone);
    // The branch that still has its upstream keeps real counts.
    let main = branches
        .iter()
        .find(|branch| branch.kind == BranchKind::Local && branch.name == "main")
        .unwrap();
    assert!(matches!(
        main.upstream.as_ref().unwrap().state,
        UpstreamState::Tracking(counts) if counts.ahead == 1 && counts.behind == 0
    ));
    assert_eq!(history_reads(&repository), 2);
}

/// Tags behave the same: an empty tag file and a tag naming a missing object are left out
/// and named, and the readable tags are the ones git lists.
#[test]
fn unreadable_tags_are_left_out_and_named() {
    let (_origin, repo) = fixture();
    repo.write(".git/refs/tags/empty", "");
    repo.write(".git/refs/tags/dangling", format!("{MISSING}\n"));
    let (mut expected, ignored) = git_refs(&repo, &["refs/tags"]);
    assert_eq!(ignored, ["refs/tags/empty"]);
    expected.retain(|name| name != "refs/tags/dangling");

    let repository = open(&repo);
    let (names, mut unreadable) = tag_names(&repository);
    unreadable.sort();
    assert_eq!(names, expected);
    assert_eq!(names, ["refs/tags/light", "refs/tags/v1.0"]);
    assert_eq!(unreadable, ["refs/tags/dangling", "refs/tags/empty"]);
    assert_eq!(repository.tags().unwrap().len(), 2);
    assert_eq!(history_reads(&repository), 2);
}

/// The likeliest crash: the ref of the branch being committed to is the empty one. git shows
/// "No commits yet" on that branch; the engine reads `HEAD` as unborn on it and still lists
/// the other branches (none of them current) and the history labels.
#[test]
fn head_on_an_unreadable_branch_reads_as_unborn_on_it() {
    let (_origin, repo) = fixture();
    repo.write(".git/refs/heads/main", "");
    let status = repo.git(&["status", "--porcelain=v2", "--branch"]);
    assert!(status.contains("# branch.oid (initial)"), "{status}");

    let repository = open(&repo);
    assert_eq!(
        repository.head().unwrap(),
        Head::Unborn {
            name: "main".into()
        }
    );
    let listed = repository.list_branches().unwrap();
    assert_eq!(listed.unreadable.len(), 1);
    assert_eq!(listed.unreadable[0].name, "refs/heads/main");
    assert!(listed.items.iter().all(|branch| !branch.is_head));
    assert!(
        listed
            .items
            .iter()
            .any(|branch| branch.full_name == "refs/heads/feature")
    );
    repository.log_refs().unwrap();
}

/// The same crash, read by the Changes list: git compares the index with nothing ("No commits
/// yet"), so every file in the index is a staged addition, and the working directory is read
/// as ever. The status must not fail because the branch file cannot be decoded.
#[test]
fn the_status_of_a_head_on_an_unreadable_branch_is_read_as_before_the_first_commit() {
    let (_origin, repo) = fixture();
    repo.write(".git/refs/heads/main", "");
    repo.write("b.txt", "changed\n");
    repo.write("c.txt", "new\n");
    let porcelain = repo.git(&["status", "--porcelain=v2"]);
    let expected: Vec<&str> = porcelain.lines().collect();
    assert_eq!(expected.len(), 3, "{porcelain}");
    assert!(expected[0].starts_with("1 A. ") && expected[0].ends_with(" a.txt"));
    assert!(expected[1].starts_with("1 AM ") && expected[1].ends_with(" b.txt"));
    assert_eq!(expected[2], "? c.txt");

    let status = open(&repo).status(&Interrupt::new()).unwrap();
    let read: Vec<_> = status
        .entries
        .iter()
        .map(|entry| (entry.path.to_string(), entry.index, entry.worktree))
        .collect();
    assert_eq!(
        read,
        [
            ("a.txt".to_owned(), Some(Change::Added), None),
            (
                "b.txt".to_owned(),
                Some(Change::Added),
                Some(Change::Modified)
            ),
            ("c.txt".to_owned(), None, Some(Change::Untracked)),
        ]
    );
}

/// A branch naming an object the repository does not have is another matter: git cannot say
/// what is staged either ("fatal: bad object HEAD"), so the status stays an error instead of
/// calling every file new.
#[test]
fn the_status_of_a_head_on_a_branch_naming_a_missing_object_stays_an_error() {
    let (_origin, repo) = fixture();
    repo.write(".git/refs/heads/main", format!("{MISSING}\n"));
    let git = repo.git_output(&["status", "--porcelain=v2"]);
    assert!(!git.status.success(), "git reads no status here either");

    assert!(open(&repo).status(&Interrupt::new()).is_err());
}

/// A branch naming a missing object, checked out: `HEAD` reads as unborn on it rather than
/// failing, so the repository still opens.
#[test]
fn head_on_a_branch_naming_a_missing_object_reads_as_unborn_on_it() {
    let (_origin, repo) = fixture();
    repo.write(".git/refs/heads/main", format!("{MISSING}\n"));
    let repository = open(&repo);
    assert_eq!(
        repository.head().unwrap(),
        Head::Unborn {
            name: "main".into()
        }
    );
    let listed = repository.list_branches().unwrap();
    assert_eq!(listed.unreadable.len(), 1);
    assert_eq!(listed.unreadable[0].name, "refs/heads/main");
}

/// A broken ref in a hidden namespace is not the user's concern: it is neither listed nor
/// reported, like the readable refs beside it.
/// Only a broken ref is left out. A `packed-refs` file that cannot be parsed is not one ref:
/// git stops ("unexpected line in .git/packed-refs"), and so does every listing, with an
/// error the caller can show, instead of quietly showing whatever the loose refs hold.
#[test]
fn a_packed_refs_file_that_cannot_be_parsed_fails_the_listing() {
    let (_origin, repo) = fixture();
    std::fs::write(
        repo.path().join(".git/packed-refs"),
        "# pack-refs with: peeled fully-peeled sorted\nnot a ref line\n",
    )
    .unwrap();
    assert!(
        !repo.git_output(&["for-each-ref"]).status.success(),
        "precondition: git stops at this file"
    );

    let repository = open(&repo);

    assert!(repository.list_branches().is_err());
    assert!(repository.list_tags().is_err());
    assert!(repository.log_refs().is_err());
}

#[test]
fn an_unreadable_ref_in_a_hidden_namespace_is_not_reported() {
    let (_origin, repo) = fixture();
    repo.write(".git/refs/heads/private/broken", "");
    repo.write(".git/refs/heads/shown", "");
    let repository = Repository::discover_with(
        repo.path(),
        RepositoryOptions {
            env: env(&repo),
            hidden_refs: HiddenRefs::new(["refs/heads/private"]),
        },
    )
    .unwrap();
    let listed = repository.list_branches().unwrap();
    let unreadable: Vec<String> = listed
        .unreadable
        .iter()
        .map(|broken| broken.name.to_string())
        .collect();
    assert_eq!(unreadable, ["refs/heads/shown"]);
}
