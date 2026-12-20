//! Committing: message fidelity, hooks, signing, amend, the first commit.

use lycoris_git::{CoAuthor, CommitOutcome, CommitRequest, Oid};
use lycoris_testkit::TestRepo;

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
        Err(lycoris_git::GitError::ReadFile { .. })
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
        .create_commit_reporting(&request("two"), |line| lines.push(line.to_owned()))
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
        .create_commit_reporting(&request("two"), |line| {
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
    let Err(lycoris_git::GitError::Refused { reason }) = &outcome else {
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
