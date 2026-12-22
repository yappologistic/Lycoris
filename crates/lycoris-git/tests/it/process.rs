//! The process runner against real git: environment, configuration, tracing, cancellation and
//! large outputs.

use std::sync::Arc;
use std::time::{Duration, Instant};

use lycoris_git::{
    GitCommand, GitEnv, GitError, Interrupt, MIN_GIT, OutputTail, STDERR_KEPT_HEAD,
    STDERR_KEPT_TAIL, ToolCommand, git_version,
};
use lycoris_testkit::TestRepo;

use crate::support::env;

/// Runs `git <args>` in `repo` with the hermetic environment and returns stdout.
fn git(repo: &TestRepo, command: GitCommand<'_>) -> String {
    let output = command.env(&env(repo)).run(&Interrupt::new()).unwrap();
    assert!(
        output.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn the_environment_table_reaches_git_and_its_children() {
    let repo = TestRepo::new();
    // An alias starting with `!` runs a shell with git's environment: print it.
    let printed = git(
        &repo,
        GitCommand::new(repo.path())
            .config("alias.show-env", "!env")
            .arg("show-env")
            .background_read(),
    );
    let vars: Vec<&str> = printed.lines().collect();
    for expected in [
        "GIT_TERMINAL_PROMPT=0",
        "GIT_EDITOR=true",
        "GIT_SEQUENCE_EDITOR=true",
        "GIT_MERGE_AUTOEDIT=no",
        "GIT_PAGER=cat",
        "PAGER=cat",
        "LC_MESSAGES=C",
        "GIT_OPTIONAL_LOCKS=0",
    ] {
        assert!(
            vars.contains(&expected),
            "{expected} missing from:\n{printed}"
        );
    }
    for removed in ["LC_ALL=", "LANGUAGE=", "GIT_DIR=", "GIT_INDEX_FILE="] {
        assert!(
            !vars.iter().any(|var| var.starts_with(removed)),
            "{removed} must be removed:\n{printed}"
        );
    }
}

#[test]
fn configuration_goes_through_the_environment_never_argv() {
    let repo = TestRepo::new();
    let output = GitCommand::new(repo.path())
        .args(["config", "--show-scope", "--get-all", "color.ui"])
        .config("lycoris.test", "yes")
        .env(&env(&repo))
        .run(&Interrupt::new())
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&output.stdout), "command\tfalse\n");
    assert_eq!(output.command, "git config --show-scope --get-all color.ui");
    let extra = git(
        &repo,
        GitCommand::new(repo.path())
            .args(["config", "--show-scope", "--get", "lycoris.test"])
            .config("lycoris.test", "yes"),
    );
    assert_eq!(extra, "command\tyes\n");
}

#[test]
fn the_user_environment_keeps_the_users_configuration_visible() {
    let user = GitEnv::user();
    assert_eq!(user.var("GIT_CONFIG_GLOBAL"), None);
    assert_eq!(user.var("HOME"), None);
}

/// A `tracing` writer that appends to a shared buffer.
#[derive(Clone, Default)]
struct Captured(Arc<parking_lot::Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn spans_and_failure_logs_never_contain_url_secrets() {
    let repo = TestRepo::script("write a.txt x\ncommit base");
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let output = tracing::subscriber::with_default(subscriber, || {
        // git echoes the unknown pathspec on stderr, so both argv and stderr carry the secret.
        GitCommand::new(repo.path())
            .args([
                "ls-files",
                "--error-unmatch",
                "--",
                "https://user:hunter2@example.invalid/repo.git",
            ])
            .env(&env(&repo))
            .run(&Interrupt::new())
            .unwrap()
    });
    assert!(String::from_utf8_lossy(&output.stderr).contains("hunter2"));
    let log = String::from_utf8(captured.0.lock().clone()).unwrap();
    assert!(
        log.contains("https://***@example.invalid/repo.git"),
        "{log}"
    );
    assert!(log.contains("exit_code=1"), "{log}");
    assert!(!log.contains("hunter2"), "{log}");
    let error = output.ensure_success().unwrap_err().to_string();
    assert!(!error.contains("hunter2"), "{error}");
}

#[test]
fn cancelling_kills_the_whole_process_group() {
    let repo = TestRepo::script("write a.txt x\ncommit base\nwrite a.txt y\nadd a.txt");
    // The hook reports progress (our cue to cancel) and then waits on a grandchild that holds
    // stderr open: the run can only return early if the whole group dies.
    repo.write(
        ".git/hooks/pre-commit",
        "#!/bin/sh\necho 'Counting objects: 1' >&2\nsleep 60 &\nwait\n",
    );
    repo.run("chmod +x .git/hooks/pre-commit");
    let interrupt = Interrupt::new();
    let trigger = interrupt.clone();
    let started = Instant::now();
    let result = GitCommand::new(repo.path())
        .args(["commit", "-m", "never"])
        .env(&env(&repo))
        .on_progress(move |_| trigger.interrupt())
        .run(&interrupt);
    assert!(
        matches!(result, Err(GitError::Cancelled { .. })),
        "{result:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(
        repo.git(&["log", "--format=%s"]),
        "base\n",
        "no commit was made"
    );
}

#[test]
fn ten_megabytes_on_every_pipe_do_not_deadlock() {
    let repo = TestRepo::new();
    let big: Vec<u8> = b"abcdefghijklmnopqrstuvwxyz"
        .iter()
        .copied()
        .cycle()
        .take(10 * 1024 * 1024)
        .collect();
    let oid = git(
        &repo,
        GitCommand::new(repo.path())
            .args(["hash-object", "-w", "--stdin"])
            .stdin(big.clone()),
    );
    let output = GitCommand::new(repo.path())
        .args(["cat-file", "blob", oid.trim()])
        .env(&env(&repo))
        .run(&Interrupt::new())
        .unwrap();
    assert_eq!(output.stdout.len(), big.len());
    assert!(output.stdout == big);

    // Both pipes at once: 10 MB on stderr while 10 MB wait on stdout.
    let noisy = GitCommand::new(repo.path())
        .config(
            "alias.noisy",
            "!head -c 10485760 /dev/zero >&2; head -c 10485760 /dev/zero",
        )
        .arg("noisy")
        .env(&env(&repo))
        .run(&Interrupt::new())
        .unwrap();
    assert_eq!(noisy.stdout.len(), 10 * 1024 * 1024);
    // stderr is kept bounded: its head and tail with a line about the 5 MiB between.
    let marker = format!(
        "\n[… {} bytes of output left out …]\n",
        10 * 1024 * 1024 - STDERR_KEPT_HEAD - STDERR_KEPT_TAIL
    );
    assert_eq!(
        noisy.stderr.len(),
        STDERR_KEPT_HEAD + marker.len() + STDERR_KEPT_TAIL
    );
}

/// A child that prints far more on stderr than is kept (a hook running a verbose test suite)
/// used to grow the app by all of it until it exited. The start (what parsers read) and the
/// end (the error) stay, with a line saying how much went between.
#[test]
fn a_long_stderr_keeps_its_start_and_its_error() {
    let noise = 20 * 1024 * 1024;
    let script = format!(
        "echo first line >&2; head -c {noise} /dev/zero | tr '\\0' x >&2; \
         echo >&2; echo 'fatal: the real error' >&2; exit 1"
    );
    let output = ToolCommand::new("sh")
        .args(["-c", &script])
        .run(&Interrupt::new())
        .unwrap();

    let printed = "first line\n".len() + noise + 1 + "fatal: the real error\n".len();
    let left_out = printed - STDERR_KEPT_HEAD - STDERR_KEPT_TAIL;
    let marker = format!("\n[… {left_out} bytes of output left out …]\n");
    assert_eq!(
        output.stderr.len(),
        STDERR_KEPT_HEAD + marker.len() + STDERR_KEPT_TAIL,
        "bounded"
    );
    assert!(output.stderr.starts_with(b"first line\nxxx"));
    let at = STDERR_KEPT_HEAD;
    assert_eq!(&output.stderr[at..at + marker.len()], marker.as_bytes());
    assert!(output.stderr.ends_with(b"xxx\nfatal: the real error\n"));
    match output.into_failure() {
        GitError::Failed { stderr, .. } => assert!(
            stderr.ends_with("fatal: the real error"),
            "the error stays complete: {stderr:?}"
        ),
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_installed_git_is_supported() {
    let repo = TestRepo::new();
    let version = git_version(&env(&repo)).unwrap();
    assert!(version >= MIN_GIT, "{version}");
}

#[test]
fn a_missing_git_is_reported_as_such() {
    let repo = TestRepo::new();
    let result = git_version(&env(&repo).with_var("PATH", "/nonexistent"));
    assert!(matches!(result, Err(GitError::GitNotFound)), "{result:?}");
}

#[test]
fn tools_get_stdin_and_report_their_output() {
    let output = ToolCommand::new("cat")
        .stdin(b"through the pipe".to_vec())
        .run(&Interrupt::new())
        .unwrap();
    assert_eq!(output.stdout, b"through the pipe");
    assert_eq!(output.command, "cat");
}

#[test]
fn detached_tools_run_without_being_waited_for() {
    let repo = TestRepo::new();
    let fifo = repo.home().join("fifo");
    let made = ToolCommand::new("mkfifo")
        .arg(&fifo)
        .run(&Interrupt::new())
        .unwrap();
    assert!(made.success());
    ToolCommand::new("sh")
        .args(["-c", "echo launched > \"$1\"", "sh"])
        .arg(&fifo)
        .spawn_detached()
        .unwrap();
    // Opening the FIFO for reading blocks until the detached child opens it for writing.
    let text = std::fs::read_to_string(&fifo).unwrap();
    assert_eq!(text, "launched\n");
}

/// What a tool prints on either pipe arrives while it still runs: the program below waits for
/// a file that is only made once its first lines were seen.
#[test]
fn a_tools_output_streams_from_both_pipes_while_it_runs() {
    let repo = TestRepo::new();
    let seen = repo.home().join("seen");
    let mut tail = OutputTail::new(10);
    let output = ToolCommand::new("/bin/sh")
        .args([
            "-c",
            "echo out; echo err >&2; n=0
             while [ ! -e \"$SEEN\" ] && [ $n -lt 200 ]; do sleep 0.05; n=$((n+1)); done
             [ -e \"$SEEN\" ] && echo after",
        ])
        .var("SEEN", &seen)
        .on_output(|bytes| {
            tail.push(bytes);
            let text = tail.text();
            if text.contains("out") && text.contains("err") {
                std::fs::write(&seen, "").unwrap();
            }
        })
        .run(&Interrupt::new())
        .unwrap();
    assert!(output.success(), "the output came only at the end");
    assert_eq!(output.stdout, b"", "nothing is held twice");
    assert_eq!(tail.last_line(), Some("after"));
}

/// Cancelling a tool that asked for it starts with what Ctrl+C sends, and reaches what the
/// tool started.
#[test]
fn a_cancelled_tool_gets_ctrl_c_and_its_children_end_with_it() {
    let repo = TestRepo::new();
    let interrupt = Interrupt::new();
    let mut tail = OutputTail::new(10);
    let started = Instant::now();
    let result = ToolCommand::new("/bin/sh")
        .args([
            "-c",
            "trap 'echo tidied; exit 1' INT; sleep 60 & echo $!; wait",
        ])
        .ctrl_c_first()
        .on_output(|bytes| {
            tail.push(bytes);
            interrupt.interrupt();
        })
        .run(&interrupt);
    assert!(
        matches!(result, Err(GitError::Cancelled { .. })),
        "{result:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(20));
    let text = tail.text();
    let (child, rest) = text.split_once('\n').expect("two lines");
    assert_eq!(rest, "tidied");
    let alive = std::path::Path::new("/proc").join(child);
    assert!(!alive.exists(), "the child {child} is gone");
    drop(repo);
}
