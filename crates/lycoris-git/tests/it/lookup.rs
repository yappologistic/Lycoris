//! Lookups checked against git: `merge_base` vs `git merge-base`, `resolve_commit` vs `git
//! rev-parse`, `files` vs `git ls-files --deduplicate`, `recent_branches` vs `@{-n}`.

use bstr::BString;
use lycoris_git::{Interrupt, Oid};
use lycoris_testkit::TestRepo;

use crate::support::open;

fn oid(repo: &TestRepo, rev: &str) -> Oid {
    repo.rev_parse(rev).parse().unwrap()
}

/// `main` and `topic` diverge after `base`; `lone` is an orphan branch with its own root.
fn diverged() -> TestRepo {
    TestRepo::script(
        "write a.txt base
         commit base
         branch topic
         write a.txt main
         commit on main
         switch topic
         write b.txt topic
         commit on topic
         git switch -q --orphan lone
         write c.txt alone
         commit lone root
         switch main",
    )
}

#[test]
fn merge_base_matches_git() {
    let repo = diverged();
    let engine = open(&repo);

    let base = engine
        .merge_base(oid(&repo, "main"), oid(&repo, "topic"))
        .unwrap();

    let expected = repo.git(&["merge-base", "main", "topic"]);
    assert_eq!(
        base.map(|oid| oid.to_string()),
        Some(expected.trim().to_owned())
    );
    assert_eq!(base, Some(oid(&repo, "main~1")));
}

#[test]
fn merge_base_of_a_commit_and_its_ancestor_is_the_ancestor() {
    let repo = diverged();
    let engine = open(&repo);

    let base = engine
        .merge_base(oid(&repo, "main"), oid(&repo, "main~1"))
        .unwrap();

    assert_eq!(base, Some(oid(&repo, "main~1")));
}

#[test]
fn unrelated_histories_have_no_merge_base() {
    let repo = diverged();
    let engine = open(&repo);

    assert!(
        !repo
            .git_output(&["merge-base", "main", "lone"])
            .status
            .success()
    );
    assert_eq!(
        engine
            .merge_base(oid(&repo, "main"), oid(&repo, "lone"))
            .unwrap(),
        None
    );
}

#[test]
fn resolve_commit_matches_rev_parse() {
    let repo = diverged();
    repo.run("git tag -a v1 -m release main~1");
    let engine = open(&repo);

    for spec in ["main", "HEAD~1", "topic", "v1", "main@{0}"] {
        let expected = repo.rev_parse(&format!("{spec}^{{commit}}"));
        assert_eq!(
            engine
                .resolve_commit(spec)
                .unwrap()
                .map(|oid| oid.to_string()),
            Some(expected),
            "{spec}"
        );
    }
    // An abbreviated id resolves to the full one.
    let full = repo.rev_parse("topic");
    assert_eq!(
        engine
            .resolve_commit(&full[..7])
            .unwrap()
            .map(|oid| oid.to_string()),
        Some(full)
    );
}

#[test]
fn resolve_commit_is_none_for_names_that_are_not_one_commit() {
    let repo = diverged();
    let engine = open(&repo);

    // Unknown, past the root, a tree, and something shaped like an option.
    for spec in ["no-such-branch", "main~5", "HEAD^{tree}", "--all", ""] {
        assert_eq!(engine.resolve_commit(spec).unwrap(), None, "{spec:?}");
    }
}

#[test]
fn files_match_ls_files_with_one_row_per_unmerged_path() {
    let repo = TestRepo::script(
        "write a.txt base
         write 'dir with space/b.txt' b
         write deep/er/c.txt c
         commit base
         branch topic
         write a.txt main
         commit on main
         switch topic
         write a.txt topic
         commit on topic
         switch main
         git! merge topic
         write new.txt intent
         git add -N new.txt",
    );
    let engine = open(&repo);

    let files = engine.files(&Interrupt::new()).unwrap();

    let expected: Vec<BString> = repo
        .git(&[
            "-c",
            "core.quotePath=false",
            "ls-files",
            "--deduplicate",
            "-z",
        ])
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(BString::from)
        .collect();
    assert_eq!(files, expected);
    assert_eq!(
        files.iter().filter(|path| *path == "a.txt").count(),
        1,
        "the conflicted path is listed once"
    );
    assert!(files.iter().any(|path| path == "new.txt"));
}

#[test]
fn files_of_an_empty_repository_are_empty() {
    let repo = TestRepo::new();
    assert_eq!(
        open(&repo).files(&Interrupt::new()).unwrap(),
        Vec::<BString>::new()
    );
}

#[test]
fn files_stop_when_interrupted() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let interrupt = Interrupt::new();
    interrupt.interrupt();

    assert!(matches!(
        open(&repo).files(&interrupt),
        Err(lycoris_git::GitError::Cancelled { .. })
    ));
}

#[test]
fn recent_branches_follow_checkout_order_like_at_minus_n() {
    let repo = TestRepo::script(
        "write a.txt one
         commit first
         branch a
         branch b
         branch c
         switch a
         switch b
         switch c
         switch main",
    );
    let engine = open(&repo);

    let recent = engine.recent_branches(10).unwrap();

    assert_eq!(recent, ["c", "b", "a"]);
    // git agrees: @{-1}, @{-2}, @{-3} are the branches checked out before, newest first.
    for (n, name) in recent.iter().enumerate() {
        let previous = format!("@{{-{}}}", n + 1);
        assert_eq!(
            repo.git(&["rev-parse", "--abbrev-ref", &previous]).trim(),
            name.to_string()
        );
    }
}

#[test]
fn recent_branches_list_each_branch_once_skip_deleted_ones_and_honour_the_limit() {
    let repo = TestRepo::script(
        "write a.txt one
         commit first
         branch a
         branch b
         branch gone
         switch a
         switch gone
         switch b
         switch a
         git switch -q --detach main
         switch main
         git branch -D gone",
    );
    let engine = open(&repo);

    // Newest first the checkouts left: (detached), a, b, gone, a, main.
    assert_eq!(engine.recent_branches(10).unwrap(), ["a", "b"]);
    assert_eq!(engine.recent_branches(1).unwrap(), ["a"]);
    assert_eq!(engine.recent_branches(0).unwrap(), Vec::<BString>::new());
}

#[test]
fn recent_branches_of_a_fresh_repository_are_empty() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    assert_eq!(
        open(&repo).recent_branches(10).unwrap(),
        Vec::<BString>::new()
    );
}

/// `commits_exist` answers as `git cat-file --batch-check` answers `<hash>^{commit}`, for the
/// full id, a 7-digit and a 4-digit prefix of every object (commits, an annotated tag, trees
/// and a thousand blobs, so some 4-digit prefixes are shared by several objects), upper-case
/// hashes, and words that are not hashes.
#[test]
fn commits_exist_matches_cat_file() {
    let repo = diverged();
    repo.git(&["tag", "-a", "v1", "-m", "release", "main"]);
    for index in 0..1000 {
        std::fs::write(
            repo.path().join(format!("blob-{index}.txt")),
            format!("{index}\n"),
        )
        .unwrap();
    }
    repo.git(&["add", "-A"]);
    repo.git(&["write-tree"]);
    // A blob sharing the first four digits of `topic`'s commit: that prefix is ambiguous, and
    // git's `^{commit}` still takes it, since only one of the two is a commit.
    let topic = repo.rev_parse("topic");
    // Each try matches 4 hex digits with odds 1 in 65536; a million all miss with odds e^-15.
    let twin = (0u32..1_000_000)
        .map(|index| format!("twin {index}\n"))
        .find(|text| {
            gix::objs::compute_hash(
                gix::hash::Kind::Sha1,
                gix::object::Kind::Blob,
                text.as_bytes(),
            )
            .is_ok_and(|id| id.to_string()[..4] == topic[..4])
        })
        .unwrap();
    repo.git_with_stdin(&["hash-object", "-w", "--stdin"], twin.as_bytes());
    let objects = repo.git(&[
        "cat-file",
        "--batch-all-objects",
        "--batch-check=%(objectname)",
    ]);
    let objects: Vec<&str> = objects.lines().collect();
    let mut prefixes = std::collections::HashMap::<&str, usize>::new();
    for object in &objects {
        *prefixes.entry(&object[..4]).or_default() += 1;
    }
    assert!(
        prefixes.values().any(|&count| count > 1),
        "some 4-digit prefixes name several objects"
    );

    let upper = repo.rev_parse("topic").to_ascii_uppercase();
    let mut hashes: Vec<&str> = objects
        .iter()
        .flat_map(|object| [*object, &object[..7], &object[..4]])
        .collect();
    hashes.extend([
        upper.as_str(),
        &topic[..4],
        "abc",
        "zzzzzzz",
        "",
        "0123456789abcdef0123456789abcdef012345678",
    ]);

    let input: String = hashes
        .iter()
        .flat_map(|hash| [*hash, "^{commit}\n"])
        .collect();
    let answered = repo.git_with_stdin(
        &["cat-file", "--batch-check=%(objectname)"],
        input.as_bytes(),
    );
    let expected: Vec<bool> = answered
        .lines()
        .map(|line| line.len() == 40 && line.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .collect();
    assert_eq!(expected.len(), hashes.len());

    let found = open(&repo).commits_exist(&hashes).unwrap();
    let differ: Vec<(&str, bool, bool)> = hashes
        .iter()
        .zip(found.iter().zip(&expected))
        .filter(|(_, (found, expected))| found != expected)
        .map(|(hash, (found, expected))| (*hash, *found, *expected))
        .collect();
    assert_eq!(differ, Vec::new(), "(hash, commits_exist, git)");
    assert!(
        found[hashes.len() - 5],
        "the prefix `topic` shares with a blob"
    );
    assert!(
        found.iter().filter(|found| **found).count() >= 5,
        "commits and the tag are found"
    );
}
