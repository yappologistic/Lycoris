//! `GitCommand`: the one way the application runs git.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::runner::{self, Output, Run, STDERR_TAIL_LINES, StderrSink, StdoutSink};
use super::{GitEnv, Interrupt, Progress, command_log, redact};
use crate::GitError;

/// A git invocation: `git <args>` in a directory, with the [`GitEnv`] overlay applied.
///
/// ```no_run
/// use lycoris_git::{GitCommand, GitEnv, Interrupt};
/// # fn demo(repo: &std::path::Path) -> Result<(), lycoris_git::GitError> {
/// let output = GitCommand::new(repo)
///     .args(["rev-parse", "HEAD"])
///     .env(&GitEnv::user())
///     .run(&Interrupt::new())?
///     .ensure_success()?;
/// # Ok(()) }
/// ```
///
/// Rules every caller follows: `--end-of-options` before user-supplied refs, `--`
/// before paths, `-z` formats where git offers them. One exception: before git 2.43.1, commands
/// that take revisions and paths on one command line (`reset`, `checkout`, `check-attr`) kept
/// `--end-of-options` among their arguments and then refused it; give them full object ids
/// followed by `--` instead (an id never starts with `-`). Configuration goes through
/// [`config`](Self::config) (`GIT_CONFIG_COUNT`), never `-c`. Each run records a `git` tracing
/// span with the redacted command line, exit code and duration, and on failure the redacted
/// tail of stderr at `debug`.
#[must_use = "a GitCommand does nothing until `run` is called"]
pub struct GitCommand<'a> {
    dir: PathBuf,
    args: Vec<OsString>,
    env: Option<GitEnv>,
    config: Vec<(String, String)>,
    stdin: Option<Vec<u8>>,
    optional_locks: bool,
    deadline: Option<Duration>,
    on_progress: Option<Box<dyn FnMut(Progress) + 'a>>,
    on_stderr: Option<StderrSink<'a>>,
    on_stdout: Option<StdoutSink<'a>>,
    ctrl_c_first: bool,
}

impl<'a> GitCommand<'a> {
    /// `git` run in `dir` (the working directory, or the git directory of a bare repository).
    /// Without [`env`](Self::env), [`GitEnv::user`] applies.
    pub fn new(dir: &Path) -> GitCommand<'a> {
        GitCommand {
            dir: dir.to_owned(),
            args: Vec::new(),
            env: None,
            config: Vec::new(),
            stdin: None,
            optional_locks: true,
            deadline: None,
            on_progress: None,
            on_stderr: None,
            on_stdout: None,
            ctrl_c_first: false,
        }
    }

    /// Appends one argument.
    pub fn arg(mut self, arg: impl AsRef<OsStr>) -> Self {
        self.args.push(arg.as_ref().to_owned());
        self
    }

    /// Appends arguments.
    pub fn args(mut self, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Self {
        self.args
            .extend(args.into_iter().map(|arg| arg.as_ref().to_owned()));
        self
    }

    /// Feeds `bytes` to stdin and then closes it (commit messages, patches, todo lists).
    pub fn stdin(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        self.stdin = Some(bytes.into());
        self
    }

    /// The environment overlay to use instead of [`GitEnv::user`].
    pub fn env(mut self, env: &GitEnv) -> Self {
        self.env = Some(env.clone());
        self
    }

    /// One configuration entry for this run only, after the environment's own entries.
    pub fn config(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.config.push((key.into(), value.into()));
        self
    }

    /// Several configuration entries for this run only, in order, as [`config`](Self::config).
    pub fn configs(mut self, entries: impl IntoIterator<Item = (String, String)>) -> Self {
        self.config.extend(entries);
        self
    }

    /// Marks this run as a background read (status, diff, log, for-each-ref): git then takes no
    /// optional locks (`GIT_OPTIONAL_LOCKS=0`), so it never refreshes `index` behind the user's
    /// back or fights a git process in their terminal.
    ///
    /// Programs a repository's configuration names are kept out elsewhere: the
    /// `core.fsmonitor` rule applies to every run [`Repository::git`](crate::Repository::git)
    /// builds, reads that would run a `textconv` program pass `--no-textconv` themselves, and
    /// previews that merge neutralise the repository's merge drivers.
    pub fn background_read(mut self) -> Self {
        self.optional_locks = false;
        self
    }

    /// Starts no file system monitor (`core.fsmonitor=false`), whatever the configuration
    /// says. For runs in a directory Lycoris has not opened as a [`crate::Repository`] (so has
    /// not read its configuration) that read the index: a repository's own `.git/config` can
    /// name any command as its monitor, and `git status` or `ls-files` would run it. The
    /// monitor only saves time.
    pub fn without_fsmonitor(mut self) -> Self {
        self.config
            .push(("core.fsmonitor".to_owned(), "false".to_owned()));
        self
    }

    /// Stops git if it is still running after `limit`, as an interrupt would (SIGTERM to the
    /// process group, SIGKILL 5 s later); [`run`](Self::run) then fails with
    /// [`GitError::TimedOut`]. For reads that wait on programs git starts and that can hang
    /// (a signature verifier asking a keyserver). Without a deadline git may run forever.
    pub fn deadline(mut self, limit: Duration) -> Self {
        self.deadline = Some(limit);
        self
    }

    /// Makes an interrupt start with SIGINT, as Ctrl+C in a terminal, and go on to SIGTERM 5 s
    /// later and SIGKILL after 5 s more. For runs that start hooks: tools that set the user's
    /// unstaged changes aside while they work put them back on Ctrl+C.
    pub(crate) fn ctrl_c_first(mut self) -> Self {
        self.ctrl_c_first = true;
        self
    }

    /// Calls `callback` on the calling thread for every progress line git prints on stderr.
    /// Pass `--progress` yourself: git reports progress to a pipe only when asked.
    pub fn on_progress(mut self, callback: impl FnMut(Progress) + 'a) -> Self {
        self.on_progress = Some(Box::new(callback));
        self
    }

    /// Streams stderr: `callback` gets every chunk git (or a hook it runs) writes, on the
    /// calling thread while git still runs, as [`on_stdout`](Self::on_stdout) does for stdout.
    /// Chunks are not lines. [`Output::stderr`] still keeps it, bounded as its docs say.
    pub fn on_stderr(mut self, callback: impl FnMut(&[u8]) + 'a) -> Self {
        self.on_stderr = Some(Box::new(callback));
        self
    }

    /// Streams stdout: `callback` gets every chunk git writes, in order, while git still runs,
    /// instead of the whole output after it exits. For long reads whose first results should
    /// be shown at once (blame, file history, searches).
    ///
    /// - **Threading:** the callback runs on the thread that called [`run`](Self::run), between
    ///   polls of the interrupt flag, so it may borrow local state and needs no `Send`. While it
    ///   runs, git keeps writing: chunks wait in memory, not in the pipe, so a slow callback
    ///   delays cancellation and holds what arrived meanwhile.
    /// - **No double buffering:** [`Output::stdout`] is empty when a callback is set; stderr
    ///   and the exit status are reported as usual.
    /// - **Chunks are not records:** a chunk ends where a pipe read ended (at most 64 KiB),
    ///   often in the middle of a line. Carry the unfinished tail over to the next call, and
    ///   treat what is left after `run` returns as the final line without its terminator.
    /// - **Cancellation:** unchanged. Interrupting mid-stream signals the process group and
    ///   `run` fails with [`GitError::Cancelled`]; chunks read before the group died may still
    ///   be delivered first, so a consumer that must stop at once checks its own
    ///   [`Interrupt`] in the callback. Set the interrupt from the callback to stop early
    ///   (enough rows).
    pub fn on_stdout(mut self, callback: impl FnMut(&[u8]) + 'a) -> Self {
        self.on_stdout = Some(Box::new(callback));
        self
    }

    /// Runs git and waits for it, returning its output whatever the exit code.
    ///
    /// Errors are failures to run (git missing, pipe errors) and cancellation through
    /// `interrupt`: the process group then receives SIGTERM, and SIGKILL 5 s later if still
    /// alive. A non-zero exit is not an error here; see [`Output::ensure_success`].
    pub fn run(self, interrupt: &Interrupt) -> Result<Output, GitError> {
        let program = OsStr::new("git");
        let shown = redact::command_line(program, &self.args);
        #[expect(
            clippy::disallowed_methods,
            reason = "the process runner is the one sanctioned place that spawns"
        )]
        let mut command = std::process::Command::new(program);
        command.args(&self.args).current_dir(&self.dir);
        let env = self.env.unwrap_or_else(GitEnv::user);
        env.apply(&mut command, &self.config);
        if !self.optional_locks {
            command.env("GIT_OPTIONAL_LOCKS", "0");
        }

        let logged = shown.clone();
        let span = tracing::debug_span!(
            "git",
            args = %shown,
            exit_code = tracing::field::Empty,
            duration_ms = tracing::field::Empty,
        );
        let _entered = span.enter();
        let started = Instant::now();
        let result = Run {
            command,
            display: shown,
            stdin: self.stdin,
            on_progress: self.on_progress,
            on_stderr: self.on_stderr,
            ctrl_c_first: self.ctrl_c_first,
            kill_grace: runner::DEFAULT_KILL_GRACE,
            pipe_grace: runner::DEFAULT_PIPE_GRACE,
            deadline: self.deadline,
        }
        .run_streaming(interrupt, self.on_stdout);
        span.record("duration_ms", started.elapsed().as_millis());
        command_log::record_result(&logged, started.elapsed(), &result);
        match &result {
            Ok(output) => {
                span.record("exit_code", output.code().unwrap_or(-1));
                if !output.success() {
                    tracing::debug!(
                        stderr = %redact::stderr_tail(&output.stderr, STDERR_TAIL_LINES),
                        "git exited unsuccessfully"
                    );
                }
            }
            Err(error) => tracing::debug!(%error, "git did not complete"),
        }
        result
    }
}

impl std::fmt::Debug for GitCommand<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitCommand")
            .field("dir", &self.dir)
            .field(
                "command",
                &redact::command_line(OsStr::new("git"), &self.args),
            )
            .finish_non_exhaustive()
    }
}
