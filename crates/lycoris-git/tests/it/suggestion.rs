//! Applying a suggested change locally, with git as the oracle: the commit's message
//! and trailers through `git log --format=%B`, its change through `git show`.

use lycoris_git::{
    CoAuthor, GitError, Interrupt, Oid, Suggestion, SuggestionCommit, SuggestionOutcome,
};
use lycoris_testkit::TestRepo;

use crate::support::open;

fn suggestion(path: &str, start: usize, end: usize, replacement: &str) -> Suggestion {
    Suggestion {
        path: path.to_owned(),
        start_line: start,
        end_line: end,
        // The old text form: empty deletes, else one line per `\n`-separated part.
        replacement: if replacement.is_empty() {
            Vec::new()
        } else {
            replacement.split('\n').map(str::to_owned).collect()
        },
    }
}

fn reviewer_commit() -> SuggestionCommit {
    SuggestionCommit {
        message: "Apply suggestions from code review".to_owned(),
        co_authors: vec![CoAuthor {
            name: "Mona Reviewer".to_owned(),
            email: "mona@example.com".to_owned(),
        }],
    }
}

fn head(repo: &TestRepo) -> Oid {
    repo.rev_parse("HEAD").parse().unwrap()
}

fn apply(repo: &TestRepo, suggestion: &Suggestion) -> SuggestionOutcome {
    open(repo)
        .apply_suggestion(
            head(repo),
            suggestion,
            &reviewer_commit(),
            &Interrupt::new(),
        )
        .unwrap()
}

#[test]
fn the_suggestion_becomes_one_commit_with_the_reviewer_as_co_author() {
    let repo = TestRepo::script("write src/lib.rs fn a() {}\\nfn b() {}\\nfn c() {}\ncommit first");
    let before = head(&repo);

    let outcome = apply(
        &repo,
        &suggestion("src/lib.rs", 2, 2, "fn b() -> u8 {\n    1\n}"),
    );

    let SuggestionOutcome::Committed { oid } = outcome else {
        panic!("expected a commit, got {outcome:?}");
    };
    assert_eq!(repo.rev_parse("HEAD"), oid.to_string());
    assert_eq!(repo.rev_parse("HEAD~1"), before.to_string());
    assert_eq!(
        repo.git(&["log", "-1", "--format=%B"]),
        "Apply suggestions from code review\n\nCo-authored-by: Mona Reviewer <mona@example.com>\n\n"
    );
    assert_eq!(
        repo.git(&["show", "--format=", "--name-only", "HEAD"]),
        "src/lib.rs\n"
    );
    assert_eq!(
        diff_lines(&repo),
        ["-fn b() {}", "+fn b() -> u8 {", "+    1", "+}"]
    );
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
}

/// The `-` and `+` lines of the last commit's change.
fn diff_lines(repo: &TestRepo) -> Vec<String> {
    repo.git(&["show", "--format=", "--unified=0", "HEAD"])
        .lines()
        .filter(|line| {
            (line.starts_with('-') || line.starts_with('+'))
                && !line.starts_with("---")
                && !line.starts_with("+++")
        })
        .map(str::to_owned)
        .collect()
}

#[test]
fn other_staged_changes_stay_staged_and_out_of_the_commit() {
    let repo = TestRepo::script(
        "write a.txt one\\ntwo\nwrite b.txt bee\ncommit first\nwrite b.txt staged\nadd b.txt",
    );

    let outcome = apply(&repo, &suggestion("a.txt", 2, 2, "TWO"));

    assert!(
        matches!(outcome, SuggestionOutcome::Committed { .. }),
        "{outcome:?}"
    );
    assert_eq!(
        repo.git(&["show", "--format=", "--name-only", "HEAD"]),
        "a.txt\n"
    );
    assert_eq!(repo.git(&["status", "--porcelain"]), "M  b.txt\n");
}

/// A file whose name is a glob is that one file, to `git status` and to `git commit` alike.
#[test]
fn a_file_named_like_a_pattern_is_only_that_file() {
    let repo = TestRepo::script(
        "write [ab].txt one\nwrite b.txt bee\ncommit first\nwrite b.txt staged\nadd b.txt",
    );

    let outcome = apply(&repo, &suggestion("[ab].txt", 1, 1, "ONE"));

    assert!(
        matches!(outcome, SuggestionOutcome::Committed { .. }),
        "{outcome:?}"
    );
    assert_eq!(
        repo.git(&["show", "--format=", "--name-only", "HEAD"]),
        "[ab].txt\n"
    );
    assert_eq!(repo.git(&["status", "--porcelain"]), "M  b.txt\n");
}

#[test]
fn a_moved_head_changes_nothing() {
    let repo = TestRepo::script("write a.txt one\ncommit first\nwrite a.txt two\ncommit second");
    let first: Oid = repo.rev_parse("HEAD~1").parse().unwrap();

    let outcome = open(&repo)
        .apply_suggestion(
            first,
            &suggestion("a.txt", 1, 1, "x"),
            &reviewer_commit(),
            &Interrupt::new(),
        )
        .unwrap();

    assert_eq!(
        outcome,
        SuggestionOutcome::HeadMoved {
            head: Some(head(&repo))
        }
    );
    assert_eq!(repo.read("a.txt"), b"two\n");
}

#[test]
fn local_changes_to_the_file_are_never_mixed_in() {
    let repo = TestRepo::script("write a.txt one\\ntwo\ncommit first\nwrite a.txt one\\nmine");

    let outcome = apply(&repo, &suggestion("a.txt", 1, 1, "ONE"));

    assert_eq!(outcome, SuggestionOutcome::LocalChanges);
    assert_eq!(repo.read("a.txt"), b"one\nmine\n");
    assert_eq!(repo.git(&["rev-list", "--count", "HEAD"]), "1\n");
}

#[test]
fn lines_that_are_gone_are_reported() {
    let repo = TestRepo::script(
        "write a.txt one\nwrite .gitignore ignored.txt\ncommit first\nwrite ignored.txt local",
    );

    assert_eq!(
        apply(&repo, &suggestion("a.txt", 2, 3, "x")),
        SuggestionOutcome::LinesGone
    );
    assert_eq!(
        apply(&repo, &suggestion("missing.txt", 1, 1, "x")),
        SuggestionOutcome::LinesGone
    );
    assert_eq!(
        apply(&repo, &suggestion("ignored.txt", 1, 1, "x")),
        SuggestionOutcome::LinesGone,
        "an ignored file is not part of the pull request"
    );
    assert_eq!(repo.read("ignored.txt"), b"local\n");
    assert_eq!(repo.git(&["rev-list", "--count", "HEAD"]), "1\n");
}

#[test]
fn a_tracked_symlink_is_never_written_through() {
    let outside = tempfile::tempdir().unwrap();
    let target = outside.path().join("victim.txt");
    std::fs::write(&target, "keep\n").unwrap();
    let repo = TestRepo::script(&format!(
        "symlink {} link.txt\ncommit first",
        target.display()
    ));

    assert_eq!(
        apply(&repo, &suggestion("link.txt", 1, 1, "owned")),
        SuggestionOutcome::LinesGone
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"keep\n");
}

#[test]
fn paths_outside_the_tree_are_refused() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    for path in ["../a.txt", "/etc/hostname", ".git/config", ":(top)a.txt"] {
        let result = open(&repo).apply_suggestion(
            head(&repo),
            &suggestion(path, 1, 1, "x"),
            &reviewer_commit(),
            &Interrupt::new(),
        );
        match path {
            // Pathspec magic is only a strange file name; it is not there.
            ":(top)a.txt" => assert_eq!(result.unwrap(), SuggestionOutcome::LinesGone),
            _ => assert!(
                matches!(result, Err(GitError::Refused { .. })),
                "{path}: {result:?}"
            ),
        }
    }
    assert_eq!(repo.read("a.txt"), b"one\n");
}

#[test]
fn line_endings_and_a_missing_final_break_are_kept() {
    let repo = TestRepo::script(
        "printf crlf.txt a\\r\\nb\\r\\nc\\r\\n\nprintf end.txt x\\ny\ncommit first",
    );

    apply(&repo, &suggestion("crlf.txt", 2, 2, "B\nB2"));
    apply(&repo, &suggestion("end.txt", 2, 2, "Y"));

    assert_eq!(repo.read("crlf.txt"), b"a\r\nB\r\nB2\r\nc\r\n");
    assert_eq!(repo.read("end.txt"), b"x\nY");
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
}

#[test]
fn an_empty_suggestion_deletes_the_lines() {
    let repo = TestRepo::script("write a.txt keep\\ndrop\\ndrop too\\nkeep\ncommit first");

    apply(&repo, &suggestion("a.txt", 2, 3, ""));

    assert_eq!(repo.git(&["show", "HEAD:a.txt"]), "keep\nkeep\n");
}

#[test]
fn a_rejecting_hook_leaves_the_file_as_it_was() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    repo.write(
        ".git/hooks/pre-commit",
        "#!/bin/sh\necho no thanks\nexit 1\n",
    );
    let path = repo.path().join(".git/hooks/pre-commit");
    let mut permissions = std::fs::metadata(&path).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
    std::fs::set_permissions(&path, permissions).unwrap();

    let outcome = apply(&repo, &suggestion("a.txt", 1, 1, "ONE"));

    assert_eq!(
        outcome,
        SuggestionOutcome::HookRejected {
            output: "no thanks".to_owned()
        }
    );
    assert_eq!(repo.read("a.txt"), b"one\n");
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
}

#[test]
fn a_cancelled_commit_leaves_the_file_as_it_was() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let interrupt = Interrupt::new();
    interrupt.interrupt();

    let result = open(&repo).apply_suggestion(
        head(&repo),
        &suggestion("a.txt", 1, 1, "ONE"),
        &reviewer_commit(),
        &interrupt,
    );

    assert!(
        matches!(result, Err(GitError::Cancelled { .. })),
        "{result:?}"
    );
    assert_eq!(repo.read("a.txt"), b"one\n");
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
}

#[test]
fn a_directory_is_not_a_file_to_change() {
    let repo = TestRepo::script("write src/lib.rs fn a() {}\ncommit first");

    assert_eq!(
        apply(&repo, &suggestion("src", 1, 1, "x")),
        SuggestionOutcome::LinesGone
    );
    assert_eq!(repo.read("src/lib.rs"), b"fn a() {}\n");
}

#[test]
fn a_path_through_a_tracked_symlinked_directory_is_never_written() {
    let outside = TestRepo::script("write victim.txt keep\ncommit first");
    let repo = TestRepo::script("write a.txt one\ncommit first");
    std::os::unix::fs::symlink(outside.path(), repo.path().join("dir")).unwrap();
    repo.git(&["add", "dir"]);
    repo.git(&["commit", "-q", "-m", "link"]);

    assert_eq!(
        apply(&repo, &suggestion("dir/victim.txt", 1, 1, "gone")),
        SuggestionOutcome::LinesGone
    );
    assert_eq!(outside.read("victim.txt"), b"keep\n");
}
