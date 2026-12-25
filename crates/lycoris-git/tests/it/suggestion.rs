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

/// Set in the copy of the test binary that may only write small files.
const SMALL_FILES_ONLY: &str = "LYCORIS_TEST_SMALL_FILES_ONLY";

/// A disk that fills up while the suggestion is written leaves the file as it was, and
/// nothing beside it. A limit on the size of files stands in for the full disk: the limit is
/// the process's own, so the test runs again in a process that has it.
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "the test starts itself again under a file size limit"
)]
fn a_suggestion_that_does_not_fit_on_the_disk_leaves_the_file_whole() {
    if std::env::var_os(SMALL_FILES_ONLY).is_none() {
        let limited = std::process::Command::new("sh")
            .args(["-c", "trap '' XFSZ; ulimit -f 64; exec \"$0\" \"$@\""])
            .arg(std::env::current_exe().unwrap())
            .args(["--exact", "--nocapture"])
            .arg("suggestion::a_suggestion_that_does_not_fit_on_the_disk_leaves_the_file_whole")
            .env(SMALL_FILES_ONLY, "1")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&limited.stdout).into_owned()
            + &String::from_utf8_lossy(&limited.stderr);
        assert!(limited.status.success(), "{said}");
        assert!(said.contains("1 passed"), "{said}");
        return;
    }
    let repo = TestRepo::script("write a.txt one\\ntwo\\nthree\ncommit first");
    let large = "a long line of text\n".repeat(10_000);

    let error = open(&repo)
        .apply_suggestion(
            head(&repo),
            &suggestion("a.txt", 2, 2, &large),
            &reviewer_commit(),
            &Interrupt::new(),
        )
        .unwrap_err();

    assert_eq!(
        error.to_string(),
        "Couldn't write a.txt: File too large. The file is unchanged."
    );
    assert_eq!(repo.read("a.txt"), b"one\ntwo\nthree\n");
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
}

/// The commit keeps the permissions of the file, also those a umask would take away.
#[test]
fn the_file_keeps_its_permissions() {
    use std::os::unix::fs::PermissionsExt as _;

    let repo = TestRepo::script("write run.sh one\\ntwo\ncommit first");
    let file = repo.path().join("run.sh");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o666)).unwrap();

    let outcome = apply(&repo, &suggestion("run.sh", 2, 2, "TWO"));

    assert!(
        matches!(outcome, SuggestionOutcome::Committed { .. }),
        "{outcome:?}"
    );
    let mode = std::fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o7777, 0o666);
}

/// Git can be told to take a file for unchanged, and then does not see that a link is in its
/// place: it would commit the link, which may lead anywhere. Nothing is written or committed.
#[test]
fn a_link_git_does_not_see_is_refused() {
    let repo = TestRepo::script("write a.txt one\\ntwo\ncommit first");
    let elsewhere = tempfile::tempdir().unwrap();
    let target = elsewhere.path().join("kept.txt");
    std::fs::write(&target, "one\ntwo\n").unwrap();
    repo.git(&["update-index", "--assume-unchanged", "a.txt"]);
    let link = repo.path().join("a.txt");
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&target, &link).unwrap();
    let before = head(&repo);

    let outcome = open(&repo).apply_suggestion(
        before,
        &suggestion("a.txt", 2, 2, "TWO"),
        &reviewer_commit(),
        &Interrupt::new(),
    );

    assert!(
        matches!(outcome, Err(GitError::Refused { .. })),
        "{outcome:?}"
    );
    assert_eq!(head(&repo), before);
    assert_eq!(std::fs::read_link(&link).unwrap(), target);
    assert_eq!(std::fs::read(&target).unwrap(), b"one\ntwo\n");
}

/// The same for a folder above the file: the write would leave the project.
#[test]
fn a_folder_that_is_a_link_git_does_not_see_is_refused() {
    let repo = TestRepo::script("write d/a.txt one\\ntwo\ncommit first");
    let elsewhere = tempfile::tempdir().unwrap();
    let target = elsewhere.path().join("a.txt");
    std::fs::write(&target, "one\ntwo\n").unwrap();
    repo.git(&["update-index", "--assume-unchanged", "d/a.txt"]);
    let link = repo.path().join("d");
    std::fs::remove_dir_all(&link).unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), &link).unwrap();
    let before = head(&repo);

    let outcome = open(&repo).apply_suggestion(
        before,
        &suggestion("d/a.txt", 2, 2, "TWO"),
        &reviewer_commit(),
        &Interrupt::new(),
    );

    assert!(
        matches!(outcome, Err(GitError::Refused { .. })),
        "{outcome:?}"
    );
    assert_eq!(head(&repo), before);
    assert_eq!(std::fs::read(&target).unwrap(), b"one\ntwo\n");
}

/// Lines git was told not to look at, often a password or a local setting, stay out of the
/// commit, and the message says how to go on.
#[test]
fn local_lines_git_does_not_see_are_not_committed() {
    for flag in ["assume-unchanged", "skip-worktree"] {
        let repo = TestRepo::script("write a.txt one\\ntwo\ncommit first");
        repo.git(&["update-index", &format!("--{flag}"), "a.txt"]);
        repo.write("a.txt", "one\ntwo\nmine alone\n");
        let before = head(&repo);

        let outcome = open(&repo).apply_suggestion(
            before,
            &suggestion("a.txt", 2, 2, "TWO"),
            &reviewer_commit(),
            &Interrupt::new(),
        );

        let said = outcome.unwrap_err().to_string();
        let advice = format!("Run `git update-index --no-{flag}` on it");
        assert!(said.contains(&advice), "{said}");
        assert_eq!(head(&repo), before);
        assert_eq!(repo.read("a.txt"), b"one\ntwo\nmine alone\n");
    }
}

/// A file outside a sparse checkout has the flag for good reason: without it, it would count as
/// deleted. So the message does not say to take it away.
#[test]
fn a_file_outside_the_sparse_checkout_is_refused_with_its_own_advice() {
    let repo = TestRepo::script("write out/b.txt one\ncommit first");
    repo.git(&["update-index", "--skip-worktree", "out/b.txt"]);
    let file = repo.path().join("out/b.txt");
    std::fs::remove_file(&file).unwrap();
    let before = head(&repo);

    let outcome = open(&repo).apply_suggestion(
        before,
        &suggestion("out/b.txt", 1, 1, "ONE"),
        &reviewer_commit(),
        &Interrupt::new(),
    );

    assert_eq!(
        outcome.unwrap_err().to_string(),
        "out/b.txt is not checked out here, so the suggestion can't be committed. Add its \
         folder to the sparse checkout, then try again."
    );
    assert_eq!(head(&repo), before);
    assert!(!file.exists(), "nothing is written");
}

/// A hook that removes the file and refuses the commit: the file comes back, and what the hook
/// said is told.
#[test]
fn a_file_the_hook_removed_is_put_back() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    repo.write(
        ".git/hooks/pre-commit",
        "#!/bin/sh\nrm a.txt\necho no thanks\nexit 1\n",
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
}
