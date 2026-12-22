//! `ToolCommand`: every subprocess that is not git (`gh`, `git-lfs`, editors, terminals, file
//! managers), with the same discipline as [`GitCommand`](super::GitCommand).

use std::cell::RefCell;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::rc::Rc;
use std::time::Instant;

use std::os::unix::process::CommandExt as _;

use super::runner::{self, Output, Run, StderrSink, StdoutSink};
use super::{GitEnv, Interrupt, Progress, command_log, env, redact};
use crate::GitError;

/// A non-git program run to completion ([`run`](Self::run)) or launched for the user
/// ([`spawn_detached`](Self::spawn_detached)).
///
/// The child inherits the user's environment minus the repository-local git variables, plus
/// any variables set here; [`git_env`](Self::git_env) applies a full [`GitEnv`] for programs
/// that drive git themselves (`git-lfs`). It runs in its own process group, with a null stdin
/// unless bytes are fed, and is traced like a git run.
#[must_use = "a ToolCommand does nothing until it is run or spawned"]
pub struct ToolCommand<'a> {
    program: OsString,
    args: Vec<OsString>,
    dir: Option<PathBuf>,
    vars: Vec<(OsString, OsString)>,
    git_env: Option<GitEnv>,
    stdin: Option<Vec<u8>>,
    on_progress: Option<Box<dyn FnMut(Progress) + 'a>>,
    deadline: Option<std::time::Duration>,
    on_stdout: Option<StdoutSink<'a>>,
    on_stderr: Option<StderrSink<'a>>,
    ctrl_c_first: bool,
}

impl<'a> ToolCommand<'a> {
    /// `program`, looked up on `PATH` unless it contains a slash.
    pub fn new(program: impl AsRef<OsStr>) -> ToolCommand<'a> {
        ToolCommand {
            program: program.as_ref().to_owned(),
            args: Vec::new(),
            dir: None,
            vars: Vec::new(),
            git_env: None,
            stdin: None,
            on_progress: None,
            deadline: None,
            on_stdout: None,
            on_stderr: None,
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

    /// The working directory (default: inherited).
    pub fn current_dir(mut self, dir: &Path) -> Self {
        self.dir = Some(dir.to_owned());
        self
    }

    /// Sets one environment variable. Never pass a token this way.
    pub fn var(mut self, name: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.vars.push((name.into(), value.into()));
        self
    }

    /// Applies `env` (variables and `GIT_CONFIG_COUNT` configuration), for programs that run
    /// git themselves.
    pub fn git_env(mut self, env: &GitEnv) -> Self {
        self.git_env = Some(env.clone());
        self
    }

    /// Feeds `bytes` to stdin and then closes it.
    pub fn stdin(mut self, bytes: impl Into<Vec<u8>>) -> Self {
        self.stdin = Some(bytes.into());
        self
    }

    /// Calls `callback` on the calling thread for every git-style progress line on stderr.
    pub fn on_progress(mut self, callback: impl FnMut(Progress) + 'a) -> Self {
        self.on_progress = Some(Box::new(callback));
        self
    }

    /// Cancels the program as timed out when it runs longer than `limit`.
    pub fn deadline(mut self, limit: std::time::Duration) -> Self {
        self.deadline = Some(limit);
        self
    }

    /// Streams what the program prints: `callback` gets every chunk of stdout and stderr on
    /// the calling thread while the program still runs, about in the order it was written.
    /// Chunks are not lines ([`OutputTail`](super::OutputTail) puts them together).
    /// [`Output::stdout`] is empty then, so a program may print without end.
    pub fn on_output(mut self, callback: impl FnMut(&[u8]) + 'a) -> Self {
        let stdout = Rc::new(RefCell::new(callback));
        let stderr = Rc::clone(&stdout);
        self.on_stdout = Some(Box::new(move |bytes| (stdout.borrow_mut())(bytes)));
        self.on_stderr = Some(Box::new(move |bytes| (stderr.borrow_mut())(bytes)));
        self
    }

    /// Starts a cancellation with SIGINT, what Ctrl+C sends in a terminal, before SIGTERM and
    /// SIGKILL: for the user's own programs, which clean up on it.
    pub fn ctrl_c_first(mut self) -> Self {
        self.ctrl_c_first = true;
        self
    }

    /// Runs the program and waits for it; cancellation works as for
    /// [`GitCommand::run`](super::GitCommand::run).
    pub fn run(self, interrupt: &Interrupt) -> Result<Output, GitError> {
        let shown = redact::command_line(&self.program, &self.args);
        let command = self.command();
        let logged = shown.clone();
        let span = tracing::debug_span!(
            "tool",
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
        if let Ok(output) = &result {
            span.record("exit_code", output.code().unwrap_or(-1));
        }
        result
    }

    /// Starts the program for the user (an editor, a terminal, a file manager) without waiting
    /// for it. Its stdio is null and it lives in its own process group, so closing Lycoris
    /// does not take it down with a terminal signal. A background thread reaps it when it
    /// exits.
    pub fn spawn_detached(self) -> Result<(), GitError> {
        let shown = redact::command_line(&self.program, &self.args);
        let mut command = self.command();
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        let mut child = command.spawn().map_err(|source| GitError::Spawn {
            command: shown.clone(),
            source,
        })?;
        tracing::info!(command = %shown, pid = child.id(), "launched");
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        Ok(())
    }

    fn command(&self) -> std::process::Command {
        #[expect(
            clippy::disallowed_methods,
            reason = "the process runner is the one sanctioned place that spawns"
        )]
        let mut command = std::process::Command::new(&self.program);
        command.args(&self.args);
        if let Some(dir) = &self.dir {
            command.current_dir(dir);
        }
        match &self.git_env {
            Some(git_env) => git_env.apply(&mut command, &[]),
            None => env::remove_repository_local(&mut command),
        }
        for (name, value) in &self.vars {
            command.env(name, value);
        }
        command
    }
}

impl std::fmt::Debug for ToolCommand<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolCommand")
            .field("command", &redact::command_line(&self.program, &self.args))
            .field("dir", &self.dir)
            .finish_non_exhaustive()
    }
}
