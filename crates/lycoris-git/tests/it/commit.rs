//! Committing: message fidelity, hooks, signing, amend, the first commit.

use lycoris_git::{
    CoAuthor, CommitOutcome, CommitRequest, DiffRequest, DiffTarget, GitError, IntegrationOutcome,
    Interrupt, MergeRequest, Oid, Operation,
};
use lycoris_testkit::TestRepo;

use crate::history_edit::{assert_refused_at_cut, shallow_of};
use crate::support::open;

fn request(message: &str) -> CommitRequest {
    CommitRequest {
        message: message.to_owned(),
        ..CommitRequest::default()
    }
}

fn committed(outcome: CommitOutcome) -> Oid {
    match outcome {
        CommitOutcome::Committed { oid, .. } => oid,
        other => panic!("expected a commit, got {other:?}"),
    }
}

/// Installs an executable hook script.
fn hook(repo: &TestRepo, name: &str, body: &str) {
    repo.write(
        &format!(".git/hooks/{name}"),
        format!("#!/bin/sh\n{body}\n"),
    );
    let path = repo.path().join(".git/hooks").join(name);
    let mut permissions = std::fs::metadata(&path).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
    std::fs::set_permissions(&path, permissions).unwrap();
}

#[test]
fn the_message_reaches_git_unchanged_apart_from_whitespace_cleanup() {
    let repo = TestRepo::script("write a.txt one\ncommit first\nwrite a.txt two\nadd a.txt");
    let message =
        "Fix the thing  \n\n#123 is fixed by this\nÜnïcödé body ✓\n\n\nTrailer-Key: value\n";
    let oid = committed(open(&repo).create_commit(&request(message)).unwrap());
    assert_eq!(repo.rev_parse("HEAD"), oid.to_string());
    assert_eq!(
        repo.git(&["log", "-1", "--format=%B"]),
        "Fix the thing\n\n#123 is fixed by this\nÜnïcödé body ✓\n\nTrailer-Key: value\n\n",
        "trailing spaces and surplus blank lines go, `#` lines and non-ASCII stay"
    );
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
}

#[test]
fn co_authors_become_trailers_after_existing_ones_and_the_sign_off() {
    let repo = TestRepo::script("write a.txt one\nadd a.txt");
    let oid = committed(
        open(&repo)
            .create_commit(&CommitRequest {
                message: "Pair work\n\nReviewed-by: Someone <someone@example.com>".to_owned(),
                co_authors: vec![
                    CoAuthor {
                        name: "Ada Lovelace".to_owned(),
                        email: "ada@example.com".to_owned(),
                    },
                    CoAuthor {
                        name: "Alan Turing".to_owned(),
                        email: "alan@example.com".to_owned(),
                    },
                ],
                signoff: true,
                ..CommitRequest::default()
            })
            .unwrap(),
    );
    let trailers = repo.git(&[
        "log",
        "-1",
        "--format=%(trailers:only,unfold)",
        &oid.to_string(),
    ]);
    assert_eq!(
        trailers,
        format!(
            "Reviewed-by: Someone <someone@example.com>\n\
             Signed-off-by: {} <{}>\n\
             Co-authored-by: Ada Lovelace <ada@example.com>\n\
             Co-authored-by: Alan Turing <alan@example.com>\n\n",
            lycoris_testkit::NAME,
            lycoris_testkit::EMAIL
        )
    );
}

#[test]
fn the_first_commit_on_an_unborn_branch_works() {
    let repo = TestRepo::script("write a.txt one\nadd a.txt");
    let oid = committed(
        open(&repo)
            .create_commit(&request("Initial commit"))
            .unwrap(),
    );
    assert_eq!(repo.rev_parse("main"), oid.to_string());
    assert_eq!(repo.git(&["rev-list", "--count", "HEAD"]), "1\n");
}

#[test]
fn nothing_staged_is_nothing_to_commit_unless_empty_commits_are_allowed() {
    let repo = TestRepo::script("write a.txt one\ncommit first\nwrite b.txt untracked");
    let engine = open(&repo);
    assert_eq!(
        engine.create_commit(&request("nothing")).unwrap(),
        CommitOutcome::NothingToCommit
    );
    let before = repo.rev_parse("HEAD");
    let oid = committed(
        engine
            .create_commit(&CommitRequest {
                message: "empty on purpose".to_owned(),
                allow_empty: true,
                ..CommitRequest::default()
            })
            .unwrap(),
    );
    assert_eq!(repo.rev_parse("HEAD~1"), before);
    assert_eq!(repo.rev_parse("HEAD"), oid.to_string());
}

#[test]
fn amend_keeps_the_author_and_replaces_head() {
    let repo = TestRepo::script("write a.txt one\ncommit first\nwrite a.txt two\ncommit second");
    repo.git(&[
        "commit",
        "--amend",
        "--no-edit",
        "--author=Original Author <original@example.com>",
    ]);
    let parent = repo.rev_parse("HEAD~1");
    repo.write("a.txt", "three\n");
    repo.git(&["add", "a.txt"]);
    let oid = committed(
        open(&repo)
            .create_commit(&CommitRequest {
                message: "second, amended".to_owned(),
                amend: true,
                ..CommitRequest::default()
            })
            .unwrap(),
    );
    assert_eq!(repo.rev_parse("HEAD"), oid.to_string());
    assert_eq!(
        repo.rev_parse("HEAD~1"),
        parent,
        "amend replaces, never adds"
    );
    assert_eq!(
        repo.git(&["log", "-1", "--format=%an <%ae>|%s"]),
        "Original Author <original@example.com>|second, amended\n"
    );
    assert_eq!(repo.git(&["show", "HEAD:a.txt"]), "three\n");
}

/// The parents the commit object of `HEAD` names: `git log` shows none where a shallow
/// clone is cut.
fn named_parents(repo: &TestRepo) -> usize {
    let head = repo.git(&["cat-file", "commit", "HEAD"]);
    let names = head.lines().take_while(|line| !line.is_empty());
    names.filter(|line| line.starts_with("parent ")).count()
}

/// A clone of depth 1 of a repository with two commits, with a staged and an unstaged change.
fn depth_one() -> TestRepo {
    let origin = TestRepo::script("write a.txt one\ncommit first\nwrite a.txt two\ncommit second");
    let clone = shallow_of(&origin, 1);
    clone.run("write b.txt staged\nadd b.txt\nwrite a.txt unstaged");
    assert_eq!(named_parents(&clone), 1);
    clone
}

fn amend(message: &str) -> CommitRequest {
    CommitRequest {
        amend: true,
        ..request(message)
    }
}

#[test]
fn amending_never_drops_the_parent_a_shallow_clone_lacks() {
    let clone = depth_one();
    let before = state(&clone);
    hook(&clone, "pre-commit", "touch hook-ran");
    let refused = open(&clone).create_commit(&amend("second, amended"));
    assert_eq!(named_parents(&clone), 1, "the branch lost its history");
    assert_refused_at_cut(&refused.unwrap_err());
    assert_eq!(state(&clone), before, "no hook ran and nothing changed");
}

#[test]
fn a_new_address_never_drops_the_parent_a_shallow_clone_lacks() {
    let clone = depth_one();
    let before = state(&clone);
    let refused = open(&clone).reauthor_head();
    assert_eq!(named_parents(&clone), 1, "the branch lost its history");
    assert_refused_at_cut(&refused.unwrap_err());
    assert_eq!(state(&clone), before);
}

#[test]
fn a_commit_above_the_cut_of_a_shallow_clone_is_made_and_amended() {
    let clone = depth_one();
    let cut = clone.rev_parse("HEAD");
    committed(open(&clone).create_commit(&request("third")).unwrap());
    assert_eq!(clone.rev_parse("HEAD~1"), cut);
    committed(
        open(&clone)
            .create_commit(&amend("third, amended"))
            .unwrap(),
    );
    assert_eq!(clone.rev_parse("HEAD~1"), cut);
    assert_eq!(clone.git(&["log", "-1", "--format=%s"]), "third, amended\n");
}

#[test]
fn a_root_that_is_the_whole_shallow_clone_can_be_amended() {
    // git lists it with the cut-off commits, but it has no parent to lose.
    let clone = shallow_of(&TestRepo::script("write a.txt one\ncommit first"), 1);
    let listed = std::fs::read_to_string(clone.path().join(".git/shallow")).unwrap();
    assert_eq!(listed.trim(), clone.rev_parse("HEAD"));
    committed(open(&clone).create_commit(&amend("only")).unwrap());
    assert_eq!(clone.git(&["log", "--format=%s"]), "only\n");
}

#[test]
fn a_failing_pre_commit_hook_is_hook_rejected_with_its_output() {
    let repo = TestRepo::script("write a.txt one\nadd a.txt");
    hook(
        &repo,
        "pre-commit",
        "echo 'lint: a.txt has problems'\necho 'details on stderr' >&2\nexit 1",
    );
    let outcome = open(&repo).create_commit(&request("blocked")).unwrap();
    let CommitOutcome::HookRejected { hook, output } = outcome else {
        panic!("expected HookRejected, got {outcome:?}");
    };
    assert_eq!(hook.as_deref(), Some("pre-commit"));
    assert!(output.contains("lint: a.txt has problems"), "{output}");
    assert!(output.contains("details on stderr"), "{output}");
    assert!(
        !repo
            .git_output(&["rev-parse", "--verify", "-q", "HEAD"])
            .status
            .success(),
        "no commit was made"
    );

    // Bypassing hooks is explicit and then commits.
    committed(
        open(&repo)
            .create_commit(&CommitRequest {
                message: "bypassed".to_owned(),
                no_verify: true,
                ..CommitRequest::default()
            })
            .unwrap(),
    );
}

#[test]
fn a_failing_commit_msg_hook_is_named_too() {
    let repo = TestRepo::script("write a.txt one\nadd a.txt");
    hook(
        &repo,
        "commit-msg",
        "echo 'message must mention a ticket' >&2\nexit 1",
    );
    let outcome = open(&repo).create_commit(&request("no ticket")).unwrap();
    assert_eq!(
        outcome,
        CommitOutcome::HookRejected {
            hook: Some("commit-msg".to_owned()),
            output: "message must mention a ticket".to_owned(),
        }
    );
}

#[test]
fn hook_output_of_a_successful_commit_is_returned() {
    let repo = TestRepo::script("write a.txt one\nadd a.txt");
    hook(&repo, "pre-commit", "echo 'checks passed' >&2");
    let outcome = open(&repo).create_commit(&request("checked")).unwrap();
    let CommitOutcome::Committed { hook_output, .. } = outcome else {
        panic!("expected a commit, got {outcome:?}");
    };
    assert_eq!(hook_output, "checks passed");
}

#[test]
fn a_failing_signing_program_is_signing_failed() {
    let repo = TestRepo::script(
        "
        write a.txt one
        add a.txt
        git config commit.gpgSign true
        ",
    );
    let signer = repo.home().join("failing-gpg");
    std::fs::write(
        &signer,
        "#!/bin/sh\necho 'gpg: signing failed: No pinentry' >&2\nexit 2\n",
    )
    .unwrap();
    let mut permissions = std::fs::metadata(&signer).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
    std::fs::set_permissions(&signer, permissions).unwrap();
    repo.git(&["config", "gpg.program", signer.to_str().unwrap()]);

    let outcome = open(&repo).create_commit(&request("signed")).unwrap();
    let CommitOutcome::SigningFailed { output } = outcome else {
        panic!("expected SigningFailed, got {outcome:?}");
    };
    assert!(output.contains("No pinentry"), "{output}");
    assert!(
        !repo
            .git_output(&["rev-parse", "--verify", "-q", "HEAD"])
            .status
            .success()
    );
}

#[test]
fn a_failing_ssh_signer_is_signing_failed() {
    // An SSH signer's error is printed as is, without the word "sign" anywhere.
    let repo = TestRepo::script(
        "
        write a.txt one
        add a.txt
        git config commit.gpgSign true
        git config gpg.format ssh
        git config user.signingKey /nonexistent/key
        ",
    );
    let signer = repo.home().join("failing-ssh-keygen");
    std::fs::write(
        &signer,
        "#!/bin/sh\necho \"Couldn't load key /nonexistent/key\" >&2\nexit 255\n",
    )
    .unwrap();
    let mut permissions = std::fs::metadata(&signer).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o755);
    std::fs::set_permissions(&signer, permissions).unwrap();
    repo.git(&["config", "gpg.ssh.program", signer.to_str().unwrap()]);

    let outcome = open(&repo).create_commit(&request("signed")).unwrap();
    let CommitOutcome::SigningFailed { output } = outcome else {
        panic!("expected SigningFailed, got {outcome:?}");
    };
    assert!(output.contains("Couldn't load key"), "{output}");
}

/// A template with a `#` comment, a `;` line and trailing blank lines.
const TEMPLATE: &str = "Why:\n# hash comment\n; semicolon line\n\n\n";

#[test]
fn the_template_drops_git_comment_lines_and_trailing_blank_lines() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    let engine = open(&repo);
    assert_eq!(engine.commit_template().unwrap(), None, "none configured");

    repo.write(".gitmessage", TEMPLATE);
    repo.git(&["config", "commit.template", ".gitmessage"]);
    assert_eq!(
        engine.commit_template().unwrap().as_deref(),
        Some("Why:\n; semicolon line")
    );

    repo.git(&["config", "core.commentChar", ";"]);
    assert_eq!(
        engine.commit_template().unwrap().as_deref(),
        Some("Why:\n# hash comment")
    );

    // With `auto` git picks a character no line starts with: nothing is a comment.
    repo.git(&["config", "core.commentChar", "auto"]);
    assert_eq!(
        engine.commit_template().unwrap().as_deref(),
        Some("Why:\n# hash comment\n; semicolon line")
    );

    // Set later in the file, `core.commentString` wins, as in git.
    repo.git(&["config", "core.commentString", "Why"]);
    assert_eq!(
        engine.commit_template().unwrap().as_deref(),
        Some("# hash comment\n; semicolon line")
    );
}

#[test]
fn the_template_path_is_expanded_as_git_does() {
    let repo = TestRepo::script("write a.txt one\ncommit first");
    std::fs::write(repo.home().join("template.txt"), "From home\n# note\n").unwrap();
    repo.git(&["config", "commit.template", "~/template.txt"]);
    assert_eq!(
        open(&repo).commit_template().unwrap().as_deref(),
        Some("From home")
    );
}

#[test]
fn a_template_of_only_comments_is_none_and_a_missing_one_is_an_error() {
    let repo = TestRepo::script("write a.txt one\ncommit first\nwrite .gitmessage # only\\n\\n");
    repo.git(&["config", "commit.template", ".gitmessage"]);
    assert_eq!(open(&repo).commit_template().unwrap(), None);

    repo.git(&["config", "commit.template", "missing.txt"]);
    assert!(matches!(
        open(&repo).commit_template(),
        Err(GitError::ReadFile { .. })
    ));
}

/// A stand-in for the user's login shell (`shell -l -i -c <script>`): rc files print noise and
/// put `tools` first on `PATH`, then the script runs.
fn fake_login_shell(repo: &TestRepo, tools: &std::path::Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let shell = repo.home().join("fake-login-shell");
    std::fs::write(
        &shell,
        format!(
            "#!/bin/sh\necho 'welcome from the rc file'\nPATH='{}':\"$PATH\"\nexport PATH\n\
             exec /bin/sh -c \"$4\"\n",
            tools.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
    shell
}

/// A hook that calls a tool only the user's login shell puts on `PATH` (as a
/// version manager or `~/.local/bin` does) works when the repository's environment carries
/// that shell; without it the hook fails with "not found", as it did when Lycoris was started
/// from a launcher.
#[test]
fn a_hook_finds_the_tools_the_login_shell_puts_on_path() {
    use std::os::unix::fs::PermissionsExt as _;
    let repo = TestRepo::script("write a.txt one\ncommit first\nwrite a.txt two\nadd a.txt");
    let tools = repo.home().join("login-only-bin");
    std::fs::create_dir_all(&tools).unwrap();
    let tool = tools.join("lint-from-login-path");
    std::fs::write(&tool, "#!/bin/sh\necho 'lint: ok' >&2\n").unwrap();
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
    hook(&repo, "pre-commit", "lint-from-login-path");

    let without = open(&repo).create_commit(&request("two")).unwrap();
    assert!(
        matches!(without, CommitOutcome::HookRejected { .. }),
        "without the login shell's PATH the hook fails: {without:?}"
    );

    let shell = lycoris_git::LoginShell::new(fake_login_shell(&repo, &tools));
    let engine = lycoris_git::Repository::discover_with(
        repo.path(),
        lycoris_git::RepositoryOptions {
            env: crate::support::env(&repo).with_login_shell(shell),
            ..lycoris_git::RepositoryOptions::default()
        },
    )
    .unwrap();
    let mut lines = Vec::new();
    let outcome = engine
        .create_commit_reporting(&request("two"), &Interrupt::new(), |line| {
            lines.push(line.to_owned());
        })
        .unwrap();
    committed(outcome);
    assert_eq!(
        lines,
        ["lint: ok"],
        "the hook's output came line by line; the rc file's noise never reached git"
    );
}

/// A hook's lines arrive while it still runs, before the commit ends.
#[test]
fn hook_lines_arrive_while_the_hook_runs() {
    let repo = TestRepo::script("write a.txt one\ncommit first\nwrite a.txt two\nadd a.txt");
    let marker = repo.home().join("hook-finished");
    hook(
        &repo,
        "pre-commit",
        &format!(
            "echo 'lint: checking' >&2\nsleep 1\necho 'lint: ok' >&2\ntouch '{}'",
            marker.display()
        ),
    );
    let mut seen = Vec::new();
    let outcome = open(&repo)
        .create_commit_reporting(&request("two"), &Interrupt::new(), |line| {
            seen.push((line.to_owned(), marker.exists()));
        })
        .unwrap();
    committed(outcome);
    let lines: Vec<&str> = seen.iter().map(|(line, _)| line.as_str()).collect();
    assert_eq!(lines, ["lint: checking", "lint: ok"]);
    assert!(
        !seen[0].1,
        "the first line came a second before the hook finished"
    );
}

/// Amending with the last commit's own changes staged away would leave it empty. git exits
/// with 1 as it does for a rejecting hook, so with a hook installed that passed, the hook
/// must not be blamed: the refusal says what to do instead.
#[test]
fn an_amend_that_would_empty_the_commit_is_refused_and_never_blamed_on_a_hook() {
    let repo = TestRepo::script("write a.txt one\ncommit first\nwrite a.txt two\ncommit second");
    let head = repo.rev_parse("HEAD");
    hook(&repo, "pre-commit", "exit 0");
    repo.write("a.txt", "one\n");
    repo.git(&["add", "a.txt"]);
    let amend = CommitRequest {
        message: "second".to_owned(),
        amend: true,
        ..CommitRequest::default()
    };
    let engine = open(&repo);
    let outcome = engine.create_commit(&amend);
    let Err(GitError::Refused { reason }) = &outcome else {
        panic!("expected a refusal, got {outcome:?}");
    };
    assert!(reason.contains("empty"), "{reason}");
    assert!(
        !reason.contains("git reset"),
        "no terminal advice: {reason}"
    );
    assert_eq!(repo.rev_parse("HEAD"), head, "nothing was committed");

    // Asking for the empty commit is the way through.
    let allowed = CommitRequest {
        allow_empty: true,
        ..amend
    };
    committed(engine.create_commit(&allowed).unwrap());
    assert_eq!(repo.git(&["diff", "HEAD~1", "HEAD", "--name-only"]), "");
}

// Cancelling.

/// Commits with `request`, cancelling as soon as a hook has printed "waiting".
fn cancelled_while_waiting(
    repo: &TestRepo,
    request: &CommitRequest,
) -> Result<CommitOutcome, GitError> {
    let interrupt = Interrupt::new();
    open(repo).create_commit_reporting(request, &interrupt, |line| {
        if line == "waiting" {
            interrupt.interrupt();
        }
    })
}

/// What a cancelled commit must leave alone: `HEAD`, the staged entries, the status, the
/// stashes, and no lock file anywhere in the git directory.
fn state(repo: &TestRepo) -> [String; 5] {
    [
        repo.rev_parse("HEAD"),
        repo.git(&["ls-files", "--stage"]),
        repo.git(&["status", "--porcelain"]),
        repo.git(&["diff"]),
        repo.git(&["stash", "list"]),
    ]
}

fn lock_files(repo: &TestRepo) -> Vec<String> {
    let mut folders = vec![repo.path().join(".git")];
    let mut found = Vec::new();
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                folders.push(path);
            } else if path
                .extension()
                .is_some_and(|extension| extension == "lock")
            {
                found.push(path.display().to_string());
            }
        }
    }
    found
}

/// One file with a staged and a further unstaged change, and an untracked file.
const PARTLY_STAGED: &str = "
    write a.txt one
    write b.txt one
    commit first
    write a.txt two
    add a.txt
    write a.txt three
    write b.txt two
    write new.txt new
";

#[test]
fn a_cancelled_commit_changes_nothing_and_ends_its_hook() {
    for amend in [false, true] {
        let repo = TestRepo::script(PARTLY_STAGED);
        let ticks = repo.home().join("ticks");
        // It stages something itself, then hangs, with a child that holds no pipe and that
        // Ctrl+C does not reach (a shell starts its background jobs that way).
        hook(
            &repo,
            "pre-commit",
            &format!(
                "git add b.txt\n\
                 (while :; do echo tick >> '{}'; sleep 0.1; done) >/dev/null 2>&1 &\n\
                 echo waiting >&2\nsleep 600",
                ticks.display()
            ),
        );
        let before = state(&repo);
        let result = cancelled_while_waiting(
            &repo,
            &CommitRequest {
                amend,
                ..request("two")
            },
        );
        assert!(
            matches!(result, Err(GitError::Cancelled { .. })),
            "{result:?}"
        );
        assert_eq!(state(&repo), before);
        assert_eq!(lock_files(&repo), Vec::<String>::new());
        let written = std::fs::read(&ticks).unwrap_or_default().len();
        std::thread::park_timeout(std::time::Duration::from_millis(500));
        let later = std::fs::read(&ticks).unwrap_or_default().len();
        assert_eq!(later, written, "what the hook started is gone");

        // Nothing is in the way of the next commit.
        hook(&repo, "pre-commit", "exit 0");
        committed(open(&repo).create_commit(&request("two")).unwrap());
    }
}

/// Checks of the staged changes read them with `git diff`, and the user's external diff program
/// stays out of what Lycoris reads itself.
#[test]
fn a_hook_can_look_at_the_changes_with_git_diff() {
    let repo = TestRepo::script(PARTLY_STAGED);
    hook(
        &repo,
        "pre-commit",
        "git diff --cached | grep -q '^+two$' || exit 1\ngit diff | grep -q '^+three$'",
    );
    committed(open(&repo).create_commit(&request("two")).unwrap());

    repo.git(&["config", "diff.external", "false"]);
    let diff = open(&repo)
        .diff(&DiffRequest::new(DiffTarget::Unstaged), &Interrupt::new())
        .unwrap();
    assert_eq!(diff.files.len(), 2);
}

/// Hook tools set the unstaged changes aside while they check the staged ones, and put them
/// back when they are stopped with Ctrl+C.
#[test]
fn a_hook_that_set_changes_aside_can_put_them_back_when_cancelled() {
    let repo = TestRepo::script(PARTLY_STAGED);
    // The line comes once the hook is inside its long step: a shell that is just starting one
    // may miss the signal.
    hook(
        &repo,
        "pre-commit",
        "git diff --binary > .git/aside\ngit checkout -q -- .\n\
         trap 'sleep 0.3; git apply .git/aside; exit 1' INT\n\
         (sleep 0.5; echo waiting >&2) &\nsleep 600",
    );
    let before = state(&repo);
    let result = cancelled_while_waiting(&repo, &request("two"));
    assert!(
        matches!(result, Err(GitError::Cancelled { .. })),
        "{result:?}"
    );
    assert_eq!(state(&repo), before);
}

#[test]
fn a_commit_that_landed_before_the_cancel_is_reported_as_made() {
    let repo = TestRepo::script(PARTLY_STAGED);
    hook(&repo, "post-commit", "echo waiting >&2\nsleep 600");
    let first = repo.rev_parse("HEAD");
    let oid = committed(cancelled_while_waiting(&repo, &request("two")).unwrap());
    assert_eq!(repo.rev_parse("HEAD"), oid.to_string());
    assert_eq!(repo.rev_parse("HEAD~1"), first);
    assert_eq!(repo.git(&["diff", "--cached"]), "");

    // Amending: the parent is the first commit again.
    let amended = committed(
        cancelled_while_waiting(
            &repo,
            &CommitRequest {
                amend: true,
                ..request("reworded")
            },
        )
        .unwrap(),
    );
    assert_ne!(amended, oid);
    assert_eq!(repo.rev_parse("HEAD~1"), first);
    assert_eq!(lock_files(&repo), Vec::<String>::new());
}

#[test]
fn a_cancelled_merge_commit_leaves_the_merge_in_progress() {
    let repo = TestRepo::script(
        "write a.txt base\ncommit first\nbranch topic\nwrite a.txt main\ncommit main\n\
         switch topic\nwrite a.txt topic\ncommit topic\nswitch main",
    );
    let outcome = open(&repo)
        .merge(&MergeRequest {
            theirs: "refs/heads/topic".into(),
            no_ff: false,
            squash: false,
        })
        .unwrap();
    assert!(matches!(outcome, IntegrationOutcome::Stopped { .. }));
    repo.write("a.txt", "both\n");
    repo.git(&["add", "a.txt"]);
    hook(&repo, "commit-msg", "echo waiting >&2\nsleep 600");
    let before = state(&repo);
    let result = cancelled_while_waiting(&repo, &request("Merge topic"));
    assert!(
        matches!(result, Err(GitError::Cancelled { .. })),
        "{result:?}"
    );
    assert_eq!(state(&repo), before);
    assert!(matches!(
        open(&repo).operation().unwrap(),
        Operation::Merge { .. }
    ));
}

/// Without an index before the commit, one made while a hook ran may be the user's own
/// `git add` in a terminal: cancelling must not throw that work away.
#[test]
fn a_cancelled_commit_keeps_the_index_staged_elsewhere_while_its_hook_ran() {
    let repo = TestRepo::new();
    repo.write("mine.txt", "staged\n");
    assert!(!repo.path().join(".git/index").exists());
    hook(&repo, "pre-commit", "echo waiting >&2\nsleep 600");
    let interrupt = Interrupt::new();
    let result = open(&repo).create_commit_reporting(
        &CommitRequest {
            allow_empty: true,
            ..request("first")
        },
        &interrupt,
        |line| {
            if line == "waiting" {
                repo.git(&["add", "mine.txt"]);
                repo.write("mine.txt", "changed since\n");
                interrupt.interrupt();
            }
        },
    );
    assert!(
        matches!(result, Err(GitError::Cancelled { .. })),
        "{result:?}"
    );
    assert_eq!(repo.git(&["show", ":mine.txt"]).trim(), "staged");
    assert_eq!(lock_files(&repo), Vec::<String>::new());
}

/// A commit message with a leading blank line must not match an unrelated concurrent commit
/// when the cancelled commit's hook exits.
#[test]
fn a_leading_blank_line_message_does_not_claim_an_unrelated_concurrent_commit() {
    let repo = TestRepo::script(PARTLY_STAGED);
    let first = repo.rev_parse("HEAD");
    // While our pre-commit hook hangs, another process makes an unrelated commit on HEAD.
    hook(
        &repo,
        "pre-commit",
        "git commit --no-verify --allow-empty -m 'unrelated concurrent commit' >/dev/null 2>&1\n\
         echo waiting >&2\nsleep 600",
    );
    let result = cancelled_while_waiting(&repo, &request("\n\nIntended summary\n"));
    assert!(
        matches!(result, Err(GitError::Cancelled { .. })),
        "unrelated concurrent commit must not be reported as ours: {result:?}"
    );
    assert_ne!(repo.rev_parse("HEAD"), first);
}
