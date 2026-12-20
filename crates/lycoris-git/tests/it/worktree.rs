//! Linked worktrees: the list, adding, moving, removing (a forced removal stashes first) and
//! pruning, each checked against `git worktree list --porcelain`.

use std::path::{Path, PathBuf};

use lycoris_git::{
    AddWorktreeOutcome, MoveWorktreeOutcome, RemoveWorktreeOutcome, Repository, RepositoryOptions,
    WorktreeBranch, WorktreeRemoval, command_log,
};
use lycoris_testkit::{TestRepo, git_in};

use crate::support::{env, open};

/// A repository with two commits and the branches `topic` and `other`, and an empty
/// directory beside it to hold worktrees.
fn fixture() -> (TestRepo, tempfile::TempDir) {
    let repo = TestRepo::script(
        "write a.txt one
         commit first
         branch topic
         branch other
         write a.txt two
         commit second",
    );
    (repo, tempfile::tempdir().unwrap())
}

/// The canonical path of `name` under `dir` (which need not exist yet).
fn under(dir: &tempfile::TempDir, name: &str) -> PathBuf {
    dir.path().canonicalize().unwrap().join(name)
}

/// git's own list: each worktree's path and branch (`None` when detached).
fn oracle(repo: &TestRepo) -> Vec<(PathBuf, Option<String>)> {
    let text = repo.git(&["worktree", "list", "--porcelain"]);
    text.split("\n\n")
        .filter(|block| !block.trim().is_empty())
        .map(|block| {
            let path = block
                .lines()
                .find_map(|line| line.strip_prefix("worktree "))
                .unwrap();
            let branch = block
                .lines()
                .find_map(|line| line.strip_prefix("branch "))
                .map(str::to_owned);
            (PathBuf::from(path), branch)
        })
        .collect()
}

/// What the engine lists, in the oracle's shape.
fn listed(engine: &Repository) -> Vec<(PathBuf, Option<String>)> {
    engine
        .worktrees()
        .unwrap()
        .into_iter()
        .map(|worktree| {
            (
                worktree.path,
                worktree.branch.map(|branch| branch.to_string()),
            )
        })
        .collect()
}

fn add(engine: &Repository, path: &Path, branch: &str) {
    let outcome = engine
        .add_worktree(path, &WorktreeBranch::Existing(branch.into()))
        .unwrap();
    assert!(
        matches!(outcome, AddWorktreeOutcome::Added { .. }),
        "{outcome:?}"
    );
}

/// The `git worktree add|move|remove` command lines recorded since `since`.
fn worktree_writes_since(since: u64) -> Vec<String> {
    command_log()
        .entries()
        .into_iter()
        .filter(|entry| entry.sequence > since)
        .map(|entry| entry.line)
        .filter(|line| {
            ["worktree add", "worktree move", "worktree remove"]
                .iter()
                .any(|write| line.contains(write))
        })
        .collect()
}

#[test]
fn the_list_is_gits_main_first_with_branch_lock_and_head() {
    let (repo, dir) = fixture();
    let engine = open(&repo);
    assert!(!engine.is_linked_worktree());
    repo.git(&[
        "worktree",
        "add",
        "-q",
        under(&dir, "wt topic").to_str().unwrap(),
        "topic",
    ]);
    repo.git(&[
        "worktree",
        "add",
        "-q",
        "--detach",
        under(&dir, "det").to_str().unwrap(),
        "HEAD",
    ]);
    repo.git(&[
        "worktree",
        "lock",
        "--reason",
        "on a usb stick",
        under(&dir, "det").to_str().unwrap(),
    ]);

    let worktrees = engine.worktrees().unwrap();

    assert_eq!(listed(&engine), oracle(&repo));
    assert_eq!(worktrees.len(), 3);
    assert!(worktrees[0].is_main);
    assert_eq!(worktrees[0].path, repo.path().canonicalize().unwrap());
    assert_eq!(worktrees[0].branch_name(), Some("main".into()));
    assert_eq!(
        worktrees[0].head.map(|oid| oid.to_string()),
        Some(repo.rev_parse("main"))
    );
    let topic = worktrees
        .iter()
        .find(|worktree| worktree.path == under(&dir, "wt topic"))
        .unwrap();
    assert!(!topic.is_main);
    assert_eq!(topic.branch_name(), Some("topic".into()));
    assert_eq!(
        topic.head.map(|oid| oid.to_string()),
        Some(repo.rev_parse("topic"))
    );
    assert_eq!((&topic.locked, &topic.prunable), (&None, &None));
    let detached = worktrees
        .iter()
        .find(|worktree| worktree.path == under(&dir, "det"))
        .unwrap();
    assert_eq!(detached.branch, None);
    assert_eq!(detached.locked, Some("on a usb stick".into()));

    // The same list from inside a linked worktree, which knows it is one.
    let linked = Repository::discover_with(
        &under(&dir, "wt topic"),
        RepositoryOptions {
            env: env(&repo),
            ..RepositoryOptions::default()
        },
    )
    .unwrap();
    assert!(linked.is_linked_worktree());
    assert_eq!(linked.worktrees().unwrap(), worktrees);
}

#[test]
fn adding_checks_out_an_existing_or_a_new_branch() {
    let (repo, dir) = fixture();
    let engine = open(&repo);

    let existing = engine
        .add_worktree(
            &under(&dir, "nested/topic"),
            &WorktreeBranch::Existing("topic".into()),
        )
        .unwrap();
    let new = engine
        .add_worktree(
            &under(&dir, "fresh"),
            &WorktreeBranch::New {
                name: "feature/fresh".into(),
                start: "topic".into(),
            },
        )
        .unwrap();

    assert_eq!(
        existing,
        AddWorktreeOutcome::Added {
            path: under(&dir, "nested/topic")
        }
    );
    assert_eq!(
        new,
        AddWorktreeOutcome::Added {
            path: under(&dir, "fresh")
        }
    );
    assert_eq!(
        oracle(&repo),
        [
            (
                repo.path().canonicalize().unwrap(),
                Some("refs/heads/main".to_owned())
            ),
            (
                under(&dir, "fresh"),
                Some("refs/heads/feature/fresh".to_owned())
            ),
            (
                under(&dir, "nested/topic"),
                Some("refs/heads/topic".to_owned())
            ),
        ]
    );
    assert_eq!(listed(&engine), oracle(&repo));
    assert_eq!(
        repo.rev_parse("feature/fresh"),
        repo.rev_parse("topic"),
        "the new branch starts where asked"
    );
    assert_eq!(
        std::fs::read_to_string(under(&dir, "fresh").join("a.txt")).unwrap(),
        "one\n",
        "the files of that commit are checked out"
    );
    assert_eq!(
        repo.git(&["status", "--porcelain"]),
        "",
        "main is untouched"
    );
}

#[test]
fn a_branch_checked_out_elsewhere_is_refused_before_git_runs() {
    let (repo, dir) = fixture();
    let engine = open(&repo);
    add(&engine, &under(&dir, "topic"), "topic");
    let before = oracle(&repo);
    let since = command_log().recorded();

    let linked = engine
        .add_worktree(
            &under(&dir, "again"),
            &WorktreeBranch::Existing("topic".into()),
        )
        .unwrap();
    let main = engine
        .add_worktree(
            &under(&dir, "main2"),
            &WorktreeBranch::Existing("main".into()),
        )
        .unwrap();

    assert_eq!(
        linked,
        AddWorktreeOutcome::CheckedOutElsewhere {
            path: under(&dir, "topic")
        }
    );
    assert_eq!(
        main,
        AddWorktreeOutcome::CheckedOutElsewhere {
            path: repo.path().canonicalize().unwrap()
        }
    );
    assert_eq!(
        worktree_writes_since(since),
        Vec::<String>::new(),
        "git worktree add never ran"
    );
    assert_eq!(oracle(&repo), before);
    assert!(!under(&dir, "again").exists());
}

#[test]
fn adding_refuses_what_cannot_work_and_changes_nothing() {
    let (repo, dir) = fixture();
    let engine = open(&repo);
    std::fs::create_dir(under(&dir, "taken")).unwrap();
    let before = oracle(&repo);
    let branches = repo.git(&["branch", "--list"]);
    let new = |name: &str, start: &str| WorktreeBranch::New {
        name: name.into(),
        start: start.into(),
    };
    let cases: [(&str, WorktreeBranch, AddWorktreeOutcome); 7] = [
        (
            "taken",
            WorktreeBranch::Existing("topic".into()),
            AddWorktreeOutcome::PathExists,
        ),
        (
            "a",
            WorktreeBranch::Existing("nope".into()),
            AddWorktreeOutcome::NoSuchBranch,
        ),
        ("b", new("topic", "main"), AddWorktreeOutcome::BranchExists),
        (
            "c",
            new("a..b", "main"),
            AddWorktreeOutcome::InvalidBranchName,
        ),
        (
            "d",
            new("-x", "main"),
            AddWorktreeOutcome::InvalidBranchName,
        ),
        (
            "e",
            new("fine", "no-such-rev"),
            AddWorktreeOutcome::InvalidStart,
        ),
        (
            "f",
            new("fine", "--detach"),
            AddWorktreeOutcome::InvalidStart,
        ),
    ];

    for (name, branch, expected) in cases {
        let outcome = engine.add_worktree(&under(&dir, name), &branch).unwrap();
        assert_eq!(outcome, expected, "{name}: {branch:?}");
    }

    assert_eq!(oracle(&repo), before);
    assert_eq!(
        repo.git(&["branch", "--list"]),
        branches,
        "no branch was made"
    );
    for name in ["a", "b", "c", "d", "e", "f"] {
        assert!(!under(&dir, name).exists(), "{name} was not created");
    }
}

#[test]
fn moving_renames_the_directory_and_git_follows() {
    let (repo, dir) = fixture();
    let engine = open(&repo);
    add(&engine, &under(&dir, "topic"), "topic");
    add(&engine, &under(&dir, "other"), "other");
    repo.git(&["worktree", "lock", under(&dir, "other").to_str().unwrap()]);

    let moved = engine
        .move_worktree(&under(&dir, "topic"), &under(&dir, "renamed"))
        .unwrap();

    assert_eq!(
        moved,
        MoveWorktreeOutcome::Moved {
            path: under(&dir, "renamed")
        }
    );
    assert!(!under(&dir, "topic").exists());
    assert_eq!(listed(&engine), oracle(&repo));
    assert!(oracle(&repo).contains(&(under(&dir, "renamed"), Some("refs/heads/topic".to_owned()))));
    assert_eq!(
        git_in(&under(&dir, "renamed"), &["status", "--porcelain"]),
        "",
        "the moved worktree still works"
    );

    // Refusals change nothing.
    let before = oracle(&repo);
    let since = command_log().recorded();
    assert_eq!(
        engine
            .move_worktree(&under(&dir, "renamed"), &under(&dir, "other"))
            .unwrap(),
        MoveWorktreeOutcome::DestinationExists,
        "git would move it into that directory"
    );
    assert_eq!(
        engine
            .move_worktree(repo.path(), &under(&dir, "main-moved"))
            .unwrap(),
        MoveWorktreeOutcome::MainWorktree
    );
    assert_eq!(
        engine
            .move_worktree(&under(&dir, "nothing"), &under(&dir, "x"))
            .unwrap(),
        MoveWorktreeOutcome::NotAWorktree
    );
    assert_eq!(
        engine
            .move_worktree(&under(&dir, "other"), &under(&dir, "y"))
            .unwrap(),
        MoveWorktreeOutcome::Locked("".into())
    );
    assert_eq!(worktree_writes_since(since), Vec::<String>::new());
    assert_eq!(oracle(&repo), before);
}

#[test]
fn removing_a_clean_worktree_keeps_its_branch() {
    let (repo, dir) = fixture();
    let engine = open(&repo);
    add(&engine, &under(&dir, "topic"), "topic");
    let tip = repo.rev_parse("topic");

    let outcome = engine
        .remove_worktree(&under(&dir, "topic"), WorktreeRemoval::IfClean)
        .unwrap();

    assert_eq!(outcome, RemoveWorktreeOutcome::Removed { stash: None });
    assert!(!under(&dir, "topic").exists());
    assert_eq!(
        oracle(&repo),
        [(
            repo.path().canonicalize().unwrap(),
            Some("refs/heads/main".to_owned())
        )]
    );
    assert_eq!(repo.rev_parse("topic"), tip, "the branch is kept");
    assert_eq!(engine.stashes().unwrap(), [], "nothing to save");
}

#[test]
fn a_dirty_worktree_is_not_removed_without_force() {
    let (repo, dir) = fixture();
    let engine = open(&repo);
    let path = under(&dir, "topic");
    add(&engine, &path, "topic");
    std::fs::write(path.join("a.txt"), "edited\n").unwrap();
    std::fs::write(path.join("new.txt"), "untracked\n").unwrap();
    let before = oracle(&repo);

    let outcome = engine
        .remove_worktree(&path, WorktreeRemoval::IfClean)
        .unwrap();

    assert_eq!(outcome, RemoveWorktreeOutcome::Dirty);
    assert_eq!(oracle(&repo), before);
    assert_eq!(
        std::fs::read_to_string(path.join("a.txt")).unwrap(),
        "edited\n"
    );
    assert_eq!(
        std::fs::read_to_string(path.join("new.txt")).unwrap(),
        "untracked\n"
    );
    assert_eq!(engine.stashes().unwrap(), [], "nothing was stashed");
}

#[test]
fn a_forced_removal_stashes_everything_first() {
    let (repo, dir) = fixture();
    let engine = open(&repo);
    let path = under(&dir, "topic");
    add(&engine, &path, "topic");
    std::fs::write(path.join("a.txt"), "edited\n").unwrap();
    std::fs::write(path.join("staged.txt"), "staged\n").unwrap();
    git_in(&path, &["add", "--", "staged.txt"]);
    std::fs::create_dir(path.join("notes")).unwrap();
    std::fs::write(path.join("notes/new.txt"), "untracked\n").unwrap();
    // What would be lost: the tracked changes against HEAD, and the untracked file.
    let lost = git_in(&path, &["diff", "HEAD"]);
    assert!(
        lost.contains("+edited") && lost.contains("+staged"),
        "{lost}"
    );
    let tip = repo.rev_parse("topic");

    let outcome = engine
        .remove_worktree(&path, WorktreeRemoval::Force)
        .unwrap();

    let RemoveWorktreeOutcome::Removed { stash: Some(stash) } = outcome else {
        panic!("{outcome:?}");
    };
    let stash = stash.to_string();
    assert!(!path.exists(), "the worktree is gone");
    assert_eq!(oracle(&repo).len(), 1);
    assert_eq!(repo.rev_parse("topic"), tip, "the branch is kept");
    assert_eq!(
        repo.git(&["stash", "show", "-p", &stash]),
        lost,
        "the stash holds exactly the tracked changes"
    );
    assert_eq!(
        repo.git(&["show", &format!("{stash}^3:notes/new.txt")]),
        "untracked\n",
        "and the untracked file"
    );
    assert_eq!(
        repo.git(&["log", "-1", "--format=%s", &stash]).trim(),
        format!(
            "On topic: Lycoris: before removing worktree {}",
            path.display()
        )
    );
    // The stash list is shared: the main worktree sees the entry.
    let stashes = engine.stashes().unwrap();
    assert_eq!(stashes.len(), 1);
    assert_eq!(stashes[0].oid.to_string(), stash);
    assert_eq!(
        repo.git(&["status", "--porcelain"]),
        "",
        "main is untouched"
    );
}

#[test]
fn a_forced_removal_that_cannot_stash_removes_nothing() {
    let (repo, dir) = fixture();
    let engine = open(&repo);
    let path = under(&dir, "topic");
    add(&engine, &path, "topic");
    // A conflicted merge in the worktree: git cannot stash over unmerged entries.
    std::fs::write(path.join("a.txt"), "theirs\n").unwrap();
    git_in(&path, &["commit", "-qam", "diverge"]);
    let merge = repo.git_output(&["-C", path.to_str().unwrap(), "merge", "main"]);
    assert!(!merge.status.success(), "the merge conflicts");
    let before = oracle(&repo);

    let result = engine.remove_worktree(&path, WorktreeRemoval::Force);

    assert!(result.is_err(), "{result:?}");
    assert_eq!(oracle(&repo), before);
    assert!(
        std::fs::read_to_string(path.join("a.txt"))
            .unwrap()
            .contains("<<<<<<<"),
        "the conflicted file is still there"
    );
}

#[test]
fn removal_refuses_the_main_a_locked_and_an_unknown_worktree() {
    let (repo, dir) = fixture();
    let engine = open(&repo);
    add(&engine, &under(&dir, "other"), "other");
    repo.git(&[
        "worktree",
        "lock",
        "--reason",
        "keep",
        under(&dir, "other").to_str().unwrap(),
    ]);
    let before = oracle(&repo);
    let since = command_log().recorded();

    for force in [WorktreeRemoval::IfClean, WorktreeRemoval::Force] {
        assert_eq!(
            engine.remove_worktree(repo.path(), force).unwrap(),
            RemoveWorktreeOutcome::MainWorktree
        );
        assert_eq!(
            engine
                .remove_worktree(&under(&dir, "other"), force)
                .unwrap(),
            RemoveWorktreeOutcome::Locked("keep".into())
        );
        assert_eq!(
            engine
                .remove_worktree(&under(&dir, "nothing"), force)
                .unwrap(),
            RemoveWorktreeOutcome::NotAWorktree
        );
    }

    assert_eq!(worktree_writes_since(since), Vec::<String>::new());
    assert_eq!(oracle(&repo), before);
    assert_eq!(engine.stashes().unwrap(), []);
}

#[test]
fn pruning_forgets_worktrees_whose_directory_is_gone() {
    let (repo, dir) = fixture();
    let engine = open(&repo);
    add(&engine, &under(&dir, "topic"), "topic");
    add(&engine, &under(&dir, "other"), "other");
    std::fs::remove_dir_all(under(&dir, "topic")).unwrap();
    let listed_before = engine.worktrees().unwrap();
    let gone = listed_before
        .iter()
        .find(|worktree| worktree.path == under(&dir, "topic"))
        .unwrap();
    assert!(gone.prunable.is_some(), "git marks it prunable");

    let pruned = engine.prune_worktrees().unwrap();

    assert_eq!(pruned, [under(&dir, "topic")]);
    assert_eq!(listed(&engine), oracle(&repo));
    assert_eq!(oracle(&repo).len(), 2, "main and the one that still exists");
    assert_eq!(engine.prune_worktrees().unwrap(), Vec::<PathBuf>::new());
    assert!(repo.rev_parse("topic").len() >= 40, "the branch is kept");
}

/// The `git worktree` processes recorded since log position `since`.
fn worktree_processes_since(since: u64) -> usize {
    command_log()
        .entries()
        .into_iter()
        .filter(|entry| entry.sequence > since && entry.line.contains("worktree"))
        .count()
}

#[test]
fn a_repository_without_linked_worktrees_lists_itself_and_starts_no_process() {
    let (repo, _dir) = fixture();
    let engine = open(&repo);
    let expected = oracle(&repo);
    let since = command_log().recorded();

    assert_eq!(listed(&engine), expected);
    assert_eq!(
        worktree_processes_since(since),
        0,
        "the list of an ordinary repository comes from its own HEAD"
    );
    let worktrees = engine.worktrees().unwrap();
    assert!(worktrees[0].is_main);
    assert_eq!(
        worktrees[0].head.map(|head| head.to_string()),
        Some(repo.rev_parse("HEAD"))
    );
}

#[test]
fn the_main_worktree_is_named_for_a_linked_worktree_only() {
    let (repo, dir) = fixture();
    let engine = open(&repo);
    let linked = under(&dir, "topic tree");
    add(&engine, &linked, "topic");
    // A submodule's `.git` file points under `modules/`, not `worktrees/`.
    let library = TestRepo::script("write lib.txt one\ncommit library");
    repo.git(&[
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "add",
        library.path().to_str().unwrap(),
        "vendor/lib",
    ]);

    assert_eq!(
        lycoris_git::main_worktree_of(&linked),
        Some(repo.path().to_owned())
    );
    assert_eq!(lycoris_git::main_worktree_of(repo.path()), None);
    assert_eq!(
        lycoris_git::main_worktree_of(&repo.path().join("vendor/lib")),
        None
    );
    assert_eq!(lycoris_git::main_worktree_of(dir.path()), None);
}

/// Git itself removes a worktree whose only extra files are ignored ones (an
/// `.env`, build output) without `--force`, deleting them where no stash can reach. The
/// engine refuses instead and names them, so the app can ask first; once forced, they go.
/// A folder name with a space and a non-ASCII letter changes nothing.
#[test]
fn a_worktree_with_ignored_files_is_removed_only_when_forced() {
    let (repo, dir) = fixture();
    let engine = open(&repo);
    let path = under(&dir, "wt ü topic");
    add(&engine, &path, "topic");
    // `info/exclude` is shared by every worktree of the repository.
    std::fs::write(repo.path().join(".git/info/exclude"), ".env\nbuild/\n").unwrap();
    std::fs::write(path.join(".env"), "SECRET=1\n").unwrap();
    std::fs::create_dir(path.join("build")).unwrap();
    std::fs::write(path.join("build/out.bin"), "x").unwrap();
    assert_eq!(
        git_in(&path, &["status", "--porcelain"]),
        "",
        "clean to git"
    );
    let before = oracle(&repo);

    let outcome = engine
        .remove_worktree(&path, WorktreeRemoval::IfClean)
        .unwrap();

    assert_eq!(
        outcome,
        RemoveWorktreeOutcome::HasIgnoredFiles {
            paths: vec![".env".into(), "build/".into()],
            count: 2,
        }
    );
    assert_eq!(oracle(&repo), before, "still a worktree");
    assert_eq!(
        std::fs::read_to_string(path.join(".env")).unwrap(),
        "SECRET=1\n",
        "the ignored file is still there"
    );

    let outcome = engine
        .remove_worktree(&path, WorktreeRemoval::Force)
        .unwrap();

    assert_eq!(outcome, RemoveWorktreeOutcome::Removed { stash: None });
    assert!(!path.exists());
    assert_eq!(oracle(&repo).len(), 1);
}

/// Adds a linked worktree of `repo` at `path` on `topic` that has a library as the
/// submodule `deps/lib`, committed there. Returns the library (the submodule's remote).
fn worktree_with_submodule(repo: &TestRepo, engine: &Repository, path: &Path) -> TestRepo {
    let library = TestRepo::script("write lib.txt one\ncommit lib one");
    // Local-path submodules need `protocol.file.allow`, set in the fixture's own global
    // configuration.
    repo.git(&["config", "--global", "protocol.file.allow", "always"]);
    add(engine, path, "topic");
    let at = path.to_str().unwrap();
    let url = library.path().to_str().unwrap();
    repo.git(&["-C", at, "submodule", "--quiet", "add", url, "deps/lib"]);
    repo.git(&["-C", at, "commit", "-q", "-m", "add the submodule"]);
    library
}

/// A linked worktree keeps its submodules' repositories in its own git
/// directory, so `git worktree remove --force` deletes every commit made in one that was
/// never pushed. The forced removal refuses while a submodule holds such work, before it
/// stashes anything, and goes through (stash first) once they hold none.
#[test]
fn a_worktree_with_submodules_is_removed_only_when_they_hold_no_work() {
    let (repo, dir) = fixture();
    let engine = open(&repo);
    let path = under(&dir, "topic");
    let _library = worktree_with_submodule(&repo, &engine, &path);
    let submodule = path.join("deps/lib");
    let inside = submodule.to_str().unwrap();
    let before = oracle(&repo);

    assert_eq!(
        engine
            .remove_worktree(&path, WorktreeRemoval::IfClean)
            .unwrap(),
        RemoveWorktreeOutcome::HasSubmodules,
        "git removes it only when forced"
    );
    assert_eq!(oracle(&repo), before);

    // A commit made in the submodule and pushed nowhere.
    std::fs::write(submodule.join("lib.txt"), "local work\n").unwrap();
    repo.git(&["-C", inside, "commit", "-q", "-a", "-m", "local only"]);
    let local_only = repo.git(&["-C", inside, "rev-parse", "HEAD"]);
    std::fs::write(path.join("a.txt"), "edited\n").unwrap();

    let outcome = engine
        .remove_worktree(&path, WorktreeRemoval::Force)
        .unwrap();

    assert_eq!(
        outcome,
        RemoveWorktreeOutcome::SubmoduleHasWork {
            paths: vec!["deps/lib".into()],
        }
    );
    assert_eq!(oracle(&repo), before, "still a worktree");
    assert_eq!(
        repo.git(&["-C", inside, "rev-parse", "HEAD"]),
        local_only,
        "the submodule's commit is still there"
    );
    assert_eq!(
        engine.stashes().unwrap(),
        [],
        "refused before anything was stashed"
    );
    assert_eq!(
        std::fs::read_to_string(path.join("a.txt")).unwrap(),
        "edited\n"
    );

    // Back on what the remote has, but with a file of its own: still work to lose.
    repo.git(&["-C", inside, "reset", "-q", "--hard", "origin/HEAD"]);
    std::fs::write(submodule.join("notes.txt"), "untracked\n").unwrap();
    assert_eq!(
        engine
            .remove_worktree(&path, WorktreeRemoval::Force)
            .unwrap(),
        RemoveWorktreeOutcome::SubmoduleHasWork {
            paths: vec!["deps/lib".into()],
        }
    );
    assert!(submodule.join("notes.txt").exists());

    // Nothing of its own left in the submodule: the worktree's change is stashed and it goes.
    std::fs::remove_file(submodule.join("notes.txt")).unwrap();
    let outcome = engine
        .remove_worktree(&path, WorktreeRemoval::Force)
        .unwrap();

    let RemoveWorktreeOutcome::Removed { stash: Some(stash) } = outcome else {
        panic!("{outcome:?}");
    };
    assert!(!path.exists(), "the worktree is gone");
    assert_eq!(oracle(&repo).len(), 1);
    let saved = repo.git(&["stash", "show", "-p", &stash.to_string()]);
    assert!(saved.contains("+edited"), "{saved}");
}

/// The removal refuses: nothing stashed, still a worktree.
fn assert_refused(
    engine: &Repository,
    repo: &TestRepo,
    path: &Path,
    paths: &[&str],
    before: &[(PathBuf, Option<String>)],
) {
    assert_eq!(
        engine
            .remove_worktree(path, WorktreeRemoval::Force)
            .unwrap(),
        RemoveWorktreeOutcome::SubmoduleHasWork {
            paths: paths.iter().map(|path| (*path).into()).collect(),
        }
    );
    assert_eq!(oracle(repo), before, "still a worktree");
    assert_eq!(engine.stashes().unwrap(), [], "nothing was stashed");
}

/// `git submodule deinit` empties the checkout but keeps the submodule's
/// repository, with its unpushed commits, in the worktree's git directory, which the forced
/// removal deletes. Before, a deinitialized submodule was skipped and its commit destroyed.
#[test]
fn a_deinitialized_submodules_unpushed_commit_refuses_the_removal() {
    let (repo, dir) = fixture();
    let engine = open(&repo);
    let path = under(&dir, "topic");
    let _library = worktree_with_submodule(&repo, &engine, &path);
    let inside = path.join("deps/lib");
    let inside = inside.to_str().unwrap();
    std::fs::write(path.join("deps/lib/lib.txt"), "local work\n").unwrap();
    repo.git(&["-C", inside, "commit", "-q", "-a", "-m", "local only"]);
    let local_only = repo.git(&["-C", inside, "rev-parse", "HEAD"]);
    let at = path.to_str().unwrap();
    repo.git(&["-C", at, "submodule", "--quiet", "deinit", "-f", "deps/lib"]);
    let module = repo.git(&["-C", at, "rev-parse", "--git-path", "modules/deps/lib"]);
    let module = path.join(module.trim());
    let before = oracle(&repo);

    assert_refused(&engine, &repo, &path, &["deps/lib"], &before);
    let kept = repo.git(&[
        "--git-dir",
        module.to_str().unwrap(),
        "cat-file",
        "-t",
        local_only.trim(),
    ]);
    assert_eq!(
        kept.trim(),
        "commit",
        "the submodule's commit is still there"
    );
}

/// A submodule inside a submodule ("nested ones included") with an unpushed
/// commit refuses the removal, named by its path from the worktree's top.
#[test]
fn a_nested_submodules_unpushed_commit_refuses_the_removal() {
    let (repo, dir) = fixture();
    let engine = open(&repo);
    let path = under(&dir, "topic");
    let library = worktree_with_submodule(&repo, &engine, &path);
    // The library gets a submodule of its own, and the worktree checks it out.
    let inner = TestRepo::script("write inner.txt one\ncommit inner one");
    let lib = library.path().to_str().unwrap();
    let url = inner.path().to_str().unwrap();
    repo.git(&[
        "-C",
        lib,
        "submodule",
        "--quiet",
        "add",
        url,
        "vendor/inner",
    ]);
    repo.git(&["-C", lib, "commit", "-q", "-m", "add the inner submodule"]);
    let outer = path.join("deps/lib");
    let outer = outer.to_str().unwrap();
    repo.git(&["-C", outer, "fetch", "-q", "origin"]);
    repo.git(&["-C", outer, "switch", "-q", "--detach", "FETCH_HEAD"]);
    repo.git(&["-C", outer, "submodule", "--quiet", "update", "--init"]);
    let nested = path.join("deps/lib/vendor/inner");
    let nested = nested.to_str().unwrap();
    // The inner commit is on a branch and the inner checkout is back on the recorded commit,
    // so the outer submodule itself is clean: only the nested look finds the work.
    let recorded = repo.git(&["-C", nested, "rev-parse", "HEAD"]);
    repo.git(&["-C", nested, "switch", "-q", "-c", "work"]);
    std::fs::write(path.join("deps/lib/vendor/inner/inner.txt"), "local\n").unwrap();
    repo.git(&["-C", nested, "commit", "-q", "-a", "-m", "inner local only"]);
    let local_only = repo.git(&["-C", nested, "rev-parse", "work"]);
    repo.git(&["-C", nested, "switch", "-q", "--detach", recorded.trim()]);
    assert_eq!(repo.git(&["-C", outer, "status", "--porcelain"]), "");
    let before = oracle(&repo);

    assert_refused(&engine, &repo, &path, &["deps/lib/vendor/inner"], &before);
    assert_eq!(
        repo.git(&["-C", nested, "rev-parse", "work"]),
        local_only,
        "the inner commit is still there"
    );
}

/// Work that is not on `HEAD` counts too: a commit on another branch of the
/// submodule, and a stash in it, each refuse the removal while `HEAD` is what the remote has
/// and the status is clean.
#[test]
fn a_submodules_side_branch_or_stash_refuses_the_removal() {
    let (repo, dir) = fixture();
    let engine = open(&repo);
    let path = under(&dir, "topic");
    let _library = worktree_with_submodule(&repo, &engine, &path);
    let inside = path.join("deps/lib");
    let inside = inside.to_str().unwrap();
    let before = oracle(&repo);

    // (a) A commit on a side branch, then back on the remote's commit.
    repo.git(&["-C", inside, "switch", "-q", "-c", "side"]);
    std::fs::write(path.join("deps/lib/lib.txt"), "side work\n").unwrap();
    repo.git(&["-C", inside, "commit", "-q", "-a", "-m", "side only"]);
    let side = repo.git(&["-C", inside, "rev-parse", "side"]);
    repo.git(&["-C", inside, "switch", "-q", "--detach", "origin/HEAD"]);
    assert_eq!(repo.git(&["-C", inside, "status", "--porcelain"]), "");
    assert_refused(&engine, &repo, &path, &["deps/lib"], &before);
    assert_eq!(repo.git(&["-C", inside, "rev-parse", "side"]), side);

    // (b) Only a stash.
    repo.git(&["-C", inside, "branch", "-q", "-D", "side"]);
    std::fs::write(path.join("deps/lib/lib.txt"), "stashed work\n").unwrap();
    repo.git(&["-C", inside, "stash", "-q"]);
    assert_eq!(repo.git(&["-C", inside, "status", "--porcelain"]), "");
    assert_refused(&engine, &repo, &path, &["deps/lib"], &before);
    let stashed = repo.git(&["-C", inside, "stash", "list"]);
    assert_eq!(
        stashed.lines().count(),
        1,
        "the stash is still there: {stashed}"
    );
}

/// When git fails to delete the folder after the changes were stashed, the
/// answer names the stash instead of being a bare error.
#[test]
fn a_failed_removal_after_the_stash_names_the_stash() {
    use std::os::unix::fs::PermissionsExt as _;

    let (repo, dir) = fixture();
    let engine = open(&repo);
    let path = under(&dir, "topic");
    add(&engine, &path, "topic");
    std::fs::write(path.join("a.txt"), "edited\n").unwrap();
    let lost = git_in(&path, &["diff", "HEAD"]);
    // An ignored file (no stash takes it) in a folder git may not delete from.
    std::fs::write(repo.path().join(".git/info/exclude"), "build/\n").unwrap();
    let build = path.join("build");
    std::fs::create_dir(&build).unwrap();
    std::fs::write(build.join("out.o"), "x").unwrap();
    std::fs::set_permissions(&build, std::fs::Permissions::from_mode(0o555)).unwrap();

    let result = engine.remove_worktree(&path, WorktreeRemoval::Force);

    // Let the temporary directory be deleted whatever is asserted below.
    std::fs::set_permissions(&build, std::fs::Permissions::from_mode(0o755)).unwrap();
    let outcome = result.unwrap();
    let RemoveWorktreeOutcome::StashedNotRemoved { stash, message } = outcome else {
        panic!("{outcome:?}");
    };
    assert!(
        message.to_string().contains("failed to delete"),
        "{message}"
    );
    assert!(build.join("out.o").exists(), "git could not remove this");
    let stashes = engine.stashes().unwrap();
    assert_eq!(stashes.len(), 1);
    assert_eq!(stashes[0].oid, stash, "the outcome names the stash made");
    assert_eq!(
        repo.git(&["stash", "show", "-p", &stash.to_string()]),
        lost,
        "which holds what the worktree had uncommitted"
    );
}

/// The entry of a bare repository is not a worktree (there is no folder
/// to open), and none of its linked worktrees is the main one.
#[test]
fn a_bare_repositorys_own_entry_is_not_listed() {
    let (repo, dir) = fixture();
    let bare = under(&dir, "bare.git");
    let linked = under(&dir, "linked");
    repo.git(&[
        "clone",
        "-q",
        "--bare",
        repo.path().to_str().unwrap(),
        bare.to_str().unwrap(),
    ]);
    repo.git(&[
        "-C",
        bare.to_str().unwrap(),
        "worktree",
        "add",
        "-q",
        linked.to_str().unwrap(),
        "topic",
    ]);
    let engine = Repository::discover_with(
        &linked,
        RepositoryOptions {
            env: env(&repo),
            ..RepositoryOptions::default()
        },
    )
    .unwrap();
    let oracle = git_in(&linked, &["worktree", "list", "--porcelain"]);
    assert!(
        oracle.contains("\nbare\n"),
        "git lists the bare one first: {oracle}"
    );

    let worktrees = engine.worktrees().unwrap();

    assert_eq!(worktrees.len(), 1, "{worktrees:?}");
    assert_eq!(worktrees[0].path, linked);
    assert!(!worktrees[0].is_main);
    assert_eq!(worktrees[0].branch_name(), Some("topic".into()));
}

/// Git lists a worktree by the path it was created under, which may run
/// through a symbolic link. The engine lists the real folder, so "is this the worktree I am
/// in" is a plain comparison, and it never removes the folder it is opened in.
#[test]
fn a_worktree_is_listed_by_its_real_folder_and_never_removes_itself() {
    let (repo, dir) = fixture();
    let engine = open(&repo);
    std::fs::create_dir(under(&dir, "real")).unwrap();
    let created = under(&dir, "real").join("topic");
    add(&engine, &created, "topic");
    // The folder moves and a link is left where it was: git still names the old path.
    std::fs::rename(under(&dir, "real"), under(&dir, "moved")).unwrap();
    std::os::unix::fs::symlink(under(&dir, "moved"), under(&dir, "real")).unwrap();
    let real = under(&dir, "moved").join("topic");
    assert_eq!(
        oracle(&repo)[1].0,
        created,
        "git's list goes through the link"
    );

    let worktrees = engine.worktrees().unwrap();

    assert_eq!(worktrees[1].path, real);
    let inside = Repository::discover_with(
        &created,
        RepositoryOptions {
            env: env(&repo),
            ..RepositoryOptions::default()
        },
    )
    .unwrap();
    assert_eq!(inside.work_dir(), real);
    for force in [WorktreeRemoval::IfClean, WorktreeRemoval::Force] {
        assert_eq!(
            inside.remove_worktree(&created, force).unwrap(),
            RemoveWorktreeOutcome::CurrentWorktree,
            "asked through the link, {force:?}"
        );
    }
    assert!(real.join("a.txt").exists(), "nothing was removed");
    assert_eq!(oracle(&repo).len(), 2);
}
