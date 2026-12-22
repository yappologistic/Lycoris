//! The spawning core shared by `GitCommand` and `ToolCommand`.
//!
//! One child per call, in its own process group (`process_group(0)`: pgid = pid), so
//! cancellation can signal everything it started (hooks, ssh, gpg, LFS filters). stdin is null
//! unless the caller feeds bytes; stdout and stderr are always piped and drained by their own
//! threads, so a child can never block on a full pipe whatever it prints. A third thread waits
//! for the exit status. The calling thread only receives events: progress lines (handed to the
//! caller's callback on the calling thread), output and completion, checking the interrupt flag
//! every [`POLL`] while it waits.
//!
//! Cancellation sends SIGTERM to the group (git's handlers remove their `*.lock` files), then
//! SIGKILL after the grace period if the group is still alive. A run that starts the user's own
//! programs ([`Run::ctrl_c_first`]) gets SIGINT before those, as Ctrl+C in a terminal sends it:
//! hook tools put back the changes they set aside on SIGINT, and rarely on SIGTERM. The call
//! returns only once the whole group is gone, also when git itself ended first and what it
//! started holds no pipe. An interrupt that arrives after
//! the child has exited changes nothing: the work is done, so the real result is returned.
//! A run with a deadline is cancelled the same way when the deadline passes while the child
//! still runs, and then fails with [`GitError::TimedOut`] instead of [`GitError::Cancelled`].
//!
//! The readers forward output as it arrives. After the child exits, the call keeps reading until
//! both pipes close or have been quiet for [`DEFAULT_PIPE_GRACE`], and then returns what it has.
//! So a background job that a hook started without redirecting its output (it inherits the
//! pipes) cannot hang the call, and output still draining is never cut off.
//!
//! A run with a stdout stream ([`Run::run_streaming`], behind `GitCommand::on_stdout`) hands
//! each stdout chunk to the caller's callback on the calling thread, in order, as the reader
//! delivers it, and keeps nothing: `Output::stdout` stays empty. Chunks are cut where the pipe
//! read ended, not at lines. Cancellation is unchanged; chunks read before the group dies are
//! still forwarded.
//!
//! stdout is kept whole (every caller parses it, or streams it). stderr is kept whole up to
//! [`STDERR_KEPT_HEAD`] + [`STDERR_KEPT_TAIL`] bytes; beyond that the run keeps its first and
//! last bytes with a line saying how much was left out between (see [`Output::stderr`]). Hooks
//! print there (git sends a hook's stdout to its stderr), so a verbose hook cannot grow the app
//! by everything it prints, while what the readers parse (the head: ref updates of a fetch,
//! paths in the way) and the error at the end both stay.

use std::io::{Read as _, Write as _};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use std::os::unix::process::CommandExt as _;

use bstr::ByteSlice as _;
use rustix::process::{Pid, Signal};

use super::{Interrupt, Progress, parse_progress};
use crate::GitError;

/// How often the waiting thread checks the interrupt flag.
const POLL: Duration = Duration::from_millis(20);

/// How long a cancelled process group has between SIGTERM and SIGKILL.
pub(crate) const DEFAULT_KILL_GRACE: Duration = Duration::from_secs(5);

/// How long the output pipes may stay quiet after the child exits, while a descendant still
/// holds them open, before the call stops reading.
pub(crate) const DEFAULT_PIPE_GRACE: Duration = Duration::from_secs(1);

/// Everything a finished subprocess printed, and how it ended.
#[derive(Clone, Debug)]
pub struct Output {
    /// The redacted command line, for messages and logs.
    pub command: String,
    /// How the process ended.
    pub status: ExitStatus,
    /// Everything it wrote to stdout.
    pub stdout: Vec<u8>,
    /// Everything it wrote to stderr, progress lines included; when that was more than
    /// [`STDERR_KEPT_HEAD`] + [`STDERR_KEPT_TAIL`] bytes, its first [`STDERR_KEPT_HEAD`] bytes, a
    /// line `[… N bytes of output left out …]`, and its last [`STDERR_KEPT_TAIL`] bytes.
    pub stderr: Vec<u8>,
}

impl Output {
    /// The exit code, or `None` if a signal ended the process.
    pub fn code(&self) -> Option<i32> {
        self.status.code()
    }

    /// Whether the process exited with code 0.
    pub fn success(&self) -> bool {
        self.status.success()
    }

    /// Returns the output if the process succeeded, else [`GitError::Failed`] with the
    /// redacted tail of stderr.
    pub fn ensure_success(self) -> Result<Output, GitError> {
        if self.success() {
            return Ok(self);
        }
        Err(self.into_failure())
    }

    /// The [`GitError::Failed`] describing this output, whatever its status.
    pub fn into_failure(self) -> GitError {
        GitError::Failed {
            status: match self.status.code() {
                Some(code) => crate::ExitCode::Code(code),
                None => crate::ExitCode::Signal,
            },
            stderr: super::redact::stderr_tail(&self.stderr, STDERR_TAIL_LINES),
            command: self.command,
        }
    }

    /// stderr for a person to read: each progress line settled to what it was last redrawn
    /// as (`\r`), then the last [`STDERR_TAIL_LINES`] lines, redacted (a fetch names its
    /// remote's URL).
    pub(crate) fn stderr_report(&self) -> String {
        let settled: Vec<&[u8]> = self
            .stderr
            .lines()
            .map(|line| {
                line.rsplit_str("\r")
                    .find(|part| !part.trim().is_empty())
                    .unwrap_or_default()
            })
            .collect();
        super::redact::stderr_tail(&bstr::join("\n", settled), STDERR_TAIL_LINES)
    }
}

/// Lines of stderr kept in errors and logs.
pub(crate) const STDERR_TAIL_LINES: usize = 20;

/// Bytes kept from the start of a long stderr: what parsers read (a fetch's ref updates, the
/// paths a checkout would overwrite) comes first.
pub const STDERR_KEPT_HEAD: usize = 4 * 1024 * 1024;

/// Bytes kept from the end of a long stderr: the error a failed command ends with.
pub const STDERR_KEPT_TAIL: usize = 1024 * 1024;

/// One prepared run.
pub(crate) struct Run<'a> {
    /// The command, with program, arguments, directory and environment already set.
    pub(crate) command: Command,
    /// The redacted command line.
    pub(crate) display: String,
    /// Bytes to write to stdin, which is closed afterwards; `None` means stdin is null.
    pub(crate) stdin: Option<Vec<u8>>,
    /// Called on the calling thread for every progress line on stderr.
    pub(crate) on_progress: Option<Box<dyn FnMut(Progress) + 'a>>,
    /// Called on the calling thread with every stderr chunk as it arrives (hook output);
    /// [`Output::stderr`] still keeps it, bounded as its docs say.
    pub(crate) on_stderr: Option<StderrSink<'a>>,
    /// Whether cancellation starts with SIGINT, a grace period before SIGTERM.
    pub(crate) ctrl_c_first: bool,
    /// Time between one signal and the next after cancellation.
    pub(crate) kill_grace: Duration,
    /// How long the pipes may stay quiet after the child exits before the call stops reading.
    pub(crate) pipe_grace: Duration,
    /// How long the child may run before it is cancelled as timed out; `None` waits forever.
    pub(crate) deadline: Option<Duration>,
}

/// The signals of a cancellation, each stronger than the last, a grace period apart.
struct Escalation {
    group: Pid,
    /// Those not sent yet.
    signals: &'static [Signal],
    grace: Duration,
    /// When the last one was sent; `None` before the cancellation.
    sent: Option<Instant>,
}

impl Escalation {
    /// Sends the next signal when the cancellation has begun and the grace period of the one
    /// before is over.
    fn step(&mut self) {
        if self.sent.is_some_and(|at| at.elapsed() >= self.grace) {
            self.send_next();
        }
    }

    fn send_next(&mut self) {
        if let Some((signal, rest)) = self.signals.split_first() {
            signal_group(self.group, *signal);
            self.signals = rest;
            self.sent = Some(Instant::now());
        }
    }

    /// Whether no further signal is due: none was asked for, or all are sent.
    fn is_done(&self) -> bool {
        self.sent.is_none() || self.signals.is_empty()
    }

    /// After a cancellation, waits until nothing of the group is left, escalating as before.
    /// A process that git started and that closed its output outlives the pipes; the caller
    /// must not go on while it may still write to the repository. Gives up a grace period
    /// after SIGKILL (a process stuck in the kernel).
    fn wait_until_gone(&mut self) {
        while let Some(at) = self.sent
            && !(self.signals.is_empty() && at.elapsed() >= self.grace)
            && rustix::process::test_kill_process_group(self.group).is_ok()
        {
            thread::park_timeout(POLL);
            self.step();
        }
    }
}

/// Which output pipe an event comes from.
#[derive(Clone, Copy)]
enum Pipe {
    Stdout,
    Stderr,
}

enum Event {
    Progress(Progress),
    /// Bytes read from a pipe.
    Output(Pipe, Vec<u8>),
    /// The pipe reached end of file, or reading it failed.
    Closed(Pipe, std::io::Result<()>),
    Exited(std::io::Result<ExitStatus>),
}

/// What the readers have delivered for one pipe.
#[derive(Default)]
struct Collected {
    bytes: Vec<u8>,
    /// `Some` once the pipe closed (or failed).
    closed: Option<std::io::Result<()>>,
}

impl Collected {
    /// The bytes, or the read error. A pipe still open (a descendant holds it after the
    /// pipe grace) yields what arrived so far.
    fn finish(self) -> std::io::Result<Vec<u8>> {
        match self.closed {
            Some(Err(error)) => Err(error),
            Some(Ok(())) | None => Ok(self.bytes),
        }
    }
}

/// stderr as a run keeps it (see [`Output::stderr`]): everything up to [`STDERR_KEPT_HEAD`] +
/// [`STDERR_KEPT_TAIL`] bytes, else the first and last bytes and a count of what went between.
#[derive(Default)]
struct KeptStderr {
    /// The first bytes, up to [`STDERR_KEPT_HEAD`].
    head: Vec<u8>,
    /// The bytes after the head. Trimmed from the front to [`STDERR_KEPT_TAIL`] whenever it
    /// reaches twice that, so it never holds more than twice the tail.
    tail: Vec<u8>,
    /// Bytes trimmed from the front of `tail`.
    left_out: u64,
    /// `Some` once the pipe closed (or failed).
    closed: Option<std::io::Result<()>>,
}

impl KeptStderr {
    /// Keeps `bytes`, the next chunk of the pipe.
    fn push(&mut self, bytes: &[u8]) {
        let room = STDERR_KEPT_HEAD
            .saturating_sub(self.head.len())
            .min(bytes.len());
        let (head, rest) = bytes.split_at(room);
        self.head.extend_from_slice(head);
        self.tail.extend_from_slice(rest);
        if self.tail.len() >= 2 * STDERR_KEPT_TAIL {
            self.trim_tail();
        }
    }

    /// Drops the front of `tail` beyond [`STDERR_KEPT_TAIL`] bytes.
    fn trim_tail(&mut self) {
        let excess = self.tail.len().saturating_sub(STDERR_KEPT_TAIL);
        if excess > 0 {
            self.tail.drain(..excess);
            self.left_out = self
                .left_out
                .saturating_add(u64::try_from(excess).unwrap_or(u64::MAX));
        }
    }

    /// The kept bytes, or the read error (as [`Collected::finish`]).
    fn finish(mut self) -> std::io::Result<Vec<u8>> {
        if let Some(Err(error)) = self.closed {
            return Err(error);
        }
        self.trim_tail();
        let mut bytes = self.head;
        if self.left_out > 0 {
            let marker = format!("\n[… {} bytes of output left out …]\n", self.left_out);
            bytes.extend_from_slice(marker.as_bytes());
        }
        bytes.extend_from_slice(&self.tail);
        Ok(bytes)
    }
}

/// What takes the stdout chunks of a streamed run, in order (see [`Run::run_streaming`]).
pub(crate) type StdoutSink<'a> = Box<dyn FnMut(&[u8]) + 'a>;

/// What takes the stderr chunks of a run as they arrive (see [`Run::on_stderr`]).
pub(crate) type StderrSink<'a> = Box<dyn FnMut(&[u8]) + 'a>;

impl Run<'_> {
    /// Runs to completion or cancellation, collecting stdout into the [`Output`]. With
    /// `on_stdout`, every stdout chunk goes to that callback on the calling thread, in order,
    /// the moment the reader delivers it, and the returned [`Output::stdout`] is empty (the
    /// output is never held as a whole).
    pub(crate) fn run_streaming(
        mut self,
        interrupt: &Interrupt,
        mut on_stdout: Option<StdoutSink<'_>>,
    ) -> Result<Output, GitError> {
        if interrupt.is_interrupted() {
            return Err(GitError::Cancelled { what: self.display });
        }
        self.command
            .stdin(if self.stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        let mut child = self.command.spawn().map_err(|source| GitError::Spawn {
            command: self.display.clone(),
            source,
        })?;
        let group = Pid::from_child(&child);
        let started = Instant::now();

        let (sender, events) = mpsc::channel();
        let stdin_writer = self.spawn_io(&mut child, &sender);
        let waiter = sender.clone();
        thread::spawn(move || {
            let _ = waiter.send(Event::Exited(child.wait()));
        });
        drop(sender);

        let mut status: Option<std::io::Result<ExitStatus>> = None;
        let mut exited = false;
        // The last output (or the exit), for the quiet period that ends reading after the exit.
        let mut last_activity = Instant::now();
        let mut stdout = Collected::default();
        let mut stderr = KeptStderr::default();
        let mut escalation = Escalation {
            group,
            signals: if self.ctrl_c_first {
                &[Signal::INT, Signal::TERM, Signal::KILL]
            } else {
                &[Signal::TERM, Signal::KILL]
            },
            grace: self.kill_grace,
            sent: None,
        };
        let mut timed_out = false;
        loop {
            match events.recv_timeout(POLL) {
                Ok(Event::Progress(progress)) => {
                    if let Some(callback) = self.on_progress.as_mut() {
                        callback(progress);
                    }
                }
                Ok(Event::Output(pipe, bytes)) => {
                    match (pipe, on_stdout.as_mut()) {
                        (Pipe::Stdout, Some(callback)) => callback(&bytes),
                        (Pipe::Stdout, None) => stdout.bytes.extend_from_slice(&bytes),
                        (Pipe::Stderr, _) => {
                            if let Some(callback) = self.on_stderr.as_mut() {
                                callback(&bytes);
                            }
                            stderr.push(&bytes);
                        }
                    }
                    last_activity = Instant::now();
                }
                Ok(Event::Closed(Pipe::Stdout, result)) => stdout.closed = Some(result),
                Ok(Event::Closed(Pipe::Stderr, result)) => stderr.closed = Some(result),
                Ok(Event::Exited(result)) => {
                    status = Some(result);
                    exited = true;
                    last_activity = Instant::now();
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                // Every sender is gone: the child exited and both pipes closed.
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            // Only a running child is cancelled; once it has exited its work is done.
            let past_deadline = self
                .deadline
                .is_some_and(|limit| started.elapsed() >= limit);
            if (interrupt.is_interrupted() || past_deadline) && escalation.sent.is_none() && !exited
            {
                escalation.send_next();
                timed_out = !interrupt.is_interrupted();
            }
            // Also reaches descendants that ignore a signal after the child itself exited.
            escalation.step();
            if exited && escalation.is_done() && last_activity.elapsed() >= self.pipe_grace {
                tracing::warn!(
                    command = %self.display,
                    "a background process still holds the output pipes; not waiting for it"
                );
                break;
            }
        }
        escalation.wait_until_gone();

        if let Some(writer) = stdin_writer
            && writer.is_finished()
        {
            // A child that exits without reading all of stdin breaks the pipe; that is its
            // business and shows in its exit status, not an I/O failure of ours. A writer still
            // blocked (a descendant holds stdin without reading) is left to end on its own.
            let _ = writer.join();
        }
        let io_error = |source| GitError::Io {
            command: self.display.clone(),
            source,
        };
        let missing = || std::io::Error::other("subprocess thread ended without reporting");
        let status = status.unwrap_or_else(|| Err(missing())).map_err(io_error)?;
        let stdout = stdout.finish().map_err(io_error)?;
        let stderr = stderr.finish().map_err(io_error)?;
        // A child that finished its work before the signal reached it reports its real result.
        if escalation.sent.is_some() && !status.success() {
            return Err(match self.deadline {
                Some(after) if timed_out => GitError::TimedOut {
                    command: self.display,
                    after,
                },
                _ => GitError::Cancelled { what: self.display },
            });
        }
        Ok(Output {
            command: self.display,
            status,
            stdout,
            stderr,
        })
    }

    /// Starts the stdin writer and the stdout and stderr readers.
    fn spawn_io(
        &mut self,
        child: &mut Child,
        sender: &mpsc::Sender<Event>,
    ) -> Option<thread::JoinHandle<()>> {
        if let Some(mut pipe) = child.stdout.take() {
            let sender = sender.clone();
            thread::spawn(move || {
                let mut chunk = vec![0u8; READ_CHUNK];
                let result = loop {
                    match pipe.read(&mut chunk) {
                        Ok(0) => break Ok(()),
                        Ok(read) => {
                            let bytes = chunk.get(..read).unwrap_or_default().to_vec();
                            if sender.send(Event::Output(Pipe::Stdout, bytes)).is_err() {
                                return;
                            }
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                        Err(error) => break Err(error),
                    }
                };
                let _ = sender.send(Event::Closed(Pipe::Stdout, result));
            });
        }
        if let Some(pipe) = child.stderr.take() {
            let sender = sender.clone();
            let parse = self.on_progress.is_some();
            thread::spawn(move || {
                let result = read_stderr(pipe, parse, &sender);
                let _ = sender.send(Event::Closed(Pipe::Stderr, result));
            });
        }
        let input = self.stdin.take()?;
        let mut pipe = child.stdin.take()?;
        Some(thread::spawn(move || {
            let _ = pipe.write_all(&input);
            // Dropping the pipe closes stdin so the child sees end of input.
        }))
    }
}

/// Bytes read from a pipe at a time.
const READ_CHUNK: usize = 64 * 1024;

/// Forwards stderr until end of file, also sending a progress event for every progress segment
/// when `parse`.
///
/// Segments end at `\r` or `\n`: git redraws a running phase with `\r`.
fn read_stderr(
    mut pipe: std::process::ChildStderr,
    parse: bool,
    sender: &mpsc::Sender<Event>,
) -> std::io::Result<()> {
    let mut chunk = vec![0u8; READ_CHUNK];
    // The unfinished segment carried over between reads (only kept when parsing).
    let mut pending = Vec::new();
    loop {
        let read = match pipe.read(&mut chunk) {
            Ok(0) => return Ok(()),
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        let bytes = chunk.get(..read).unwrap_or_default();
        if parse {
            pending.extend_from_slice(bytes);
            let mut start = 0;
            while let Some(end) = pending
                .get(start..)
                .and_then(|rest| rest.find_byteset(b"\r\n"))
            {
                let segment = pending.get(start..start + end).unwrap_or_default();
                if let Some(progress) = parse_progress(&String::from_utf8_lossy(segment)) {
                    let _ = sender.send(Event::Progress(progress));
                }
                start += end + 1;
            }
            pending.drain(..start);
        }
        if sender
            .send(Event::Output(Pipe::Stderr, bytes.to_vec()))
            .is_err()
        {
            // The call has returned; nobody reads this any more.
            return Ok(());
        }
    }
}

/// Sends `signal` to the process group led by `group`. A group that is already gone is fine.
fn signal_group(group: Pid, signal: Signal) {
    if let Err(error) = rustix::process::kill_process_group(group, signal)
        && error != rustix::io::Errno::SRCH
    {
        tracing::warn!(%error, ?signal, "cannot signal the subprocess group");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::redact;

    fn shell(script: &str) -> Run<'static> {
        #[expect(
            clippy::disallowed_methods,
            reason = "a test of the spawning core itself"
        )]
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        Run {
            display: redact::command_line(command.get_program(), &["-c", script]),
            command,
            stdin: None,
            on_progress: None,
            on_stderr: None,
            ctrl_c_first: false,
            kill_grace: DEFAULT_KILL_GRACE,
            pipe_grace: DEFAULT_PIPE_GRACE,
            deadline: None,
        }
    }

    #[test]
    fn a_group_that_ignores_sigterm_is_killed_after_the_grace_period() {
        let interrupt = Interrupt::new();
        let trigger = interrupt.clone();
        let mut run = shell("trap '' TERM; echo 'Counting objects: 1' >&2; sleep 60 & wait");
        run.kill_grace = Duration::from_millis(200);
        run.on_progress = Some(Box::new(move |_| trigger.interrupt()));
        let started = Instant::now();
        let result = run.run_streaming(&interrupt, None);
        assert!(
            matches!(result, Err(GitError::Cancelled { .. })),
            "{result:?}"
        );
        // `sleep 60` holds stderr open: returning early proves the whole group was killed.
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "{:?}",
            started.elapsed()
        );
    }

    /// What the child started may hold no pipe: the call still ends it, and sends SIGINT first
    /// when asked, so that it can clean up.
    #[test]
    fn a_cancelled_group_is_gone_when_the_call_returns() {
        let dir = tempfile::tempdir().unwrap();
        let (cleaned, late) = (dir.path().join("cleaned"), dir.path().join("late"));
        for (ctrl_c_first, body) in [
            // Puts things back on Ctrl+C, slowly.
            (
                true,
                format!("trap 'sleep 0.3; touch {}; exit 1' INT", cleaned.display()),
            ),
            // Ignores everything it can.
            (true, "trap '' INT TERM".to_owned()),
            (false, "trap '' TERM".to_owned()),
        ] {
            let interrupt = Interrupt::new();
            let trigger = interrupt.clone();
            let mut run = shell(&format!(
                "sh -c \"{body}; echo 'Counting objects: 1' >&2; exec >/dev/null 2>&1; \
                 for i in 1 2 3 4 5 6 7 8 9 10 11 12; do sleep 0.2; done; touch {}\"",
                late.display()
            ));
            run.ctrl_c_first = ctrl_c_first;
            run.kill_grace = Duration::from_millis(if body.contains("sleep") { 5000 } else { 200 });
            run.on_progress = Some(Box::new(move |_| trigger.interrupt()));
            let result = run.run_streaming(&interrupt, None);
            assert!(
                matches!(result, Err(GitError::Cancelled { .. })),
                "{result:?}"
            );
            assert!(cleaned.exists(), "{body}: it had time to clean up");
        }
        thread::park_timeout(Duration::from_secs(3));
        assert!(!late.exists(), "nothing went on running");
    }

    #[test]
    fn a_background_job_holding_the_pipes_does_not_hang_the_call() {
        // Like a hook that starts a job without redirecting its output: `sleep` inherits both
        // pipes and keeps them open after the shell exits.
        let mut run = shell("echo out; echo err >&2; sleep 5 &");
        run.pipe_grace = Duration::from_millis(200);
        let started = Instant::now();
        let output = run.run_streaming(&Interrupt::new(), None).unwrap();
        assert!(output.success());
        assert_eq!(output.stdout, b"out\n");
        assert_eq!(output.stderr, b"err\n");
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn an_interrupt_after_the_child_exited_returns_the_real_result() {
        let interrupt = Interrupt::new();
        let trigger = interrupt.clone();
        // The background job keeps the pipes open after the shell exits and prints a progress
        // line a little later; the callback sets the interrupt in that window.
        let mut run = shell("echo done; (sleep 0.2; echo 'Counting objects: 1' >&2; sleep 3) &");
        run.pipe_grace = Duration::from_millis(600);
        run.on_progress = Some(Box::new(move |_| trigger.interrupt()));
        let output = run.run_streaming(&interrupt, None).unwrap();
        assert!(interrupt.is_interrupted(), "the progress line arrived");
        assert!(output.success());
        assert_eq!(output.stdout, b"done\n");
    }

    #[test]
    fn a_child_still_running_at_its_deadline_is_stopped_as_timed_out() {
        let mut run = shell("sleep 60");
        run.deadline = Some(Duration::from_millis(200));
        let started = Instant::now();
        let result = run.run_streaming(&Interrupt::new(), None);
        assert!(
            matches!(result, Err(GitError::TimedOut { after, .. }) if after == Duration::from_millis(200)),
            "{result:?}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_child_that_finishes_before_its_deadline_returns_its_result() {
        let mut run = shell("echo quick");
        run.deadline = Some(Duration::from_secs(30));
        let output = run.run_streaming(&Interrupt::new(), None).unwrap();
        assert!(output.success());
        assert_eq!(output.stdout, b"quick\n");
    }

    #[test]
    fn an_interrupt_set_before_spawning_runs_nothing() {
        let interrupt = Interrupt::new();
        interrupt.interrupt();
        let result = shell("exit 0").run_streaming(&interrupt, None);
        assert!(matches!(result, Err(GitError::Cancelled { .. })));
    }

    #[test]
    fn a_stdout_stream_gets_every_chunk_and_the_output_keeps_none() {
        let mut seen = Vec::new();
        let output = shell("printf 'one\\ntw'; printf 'o\\n'; echo err >&2")
            .run_streaming(
                &Interrupt::new(),
                Some(Box::new(|chunk: &[u8]| seen.extend_from_slice(chunk))),
            )
            .unwrap();
        assert!(output.success());
        assert!(output.stdout.is_empty(), "nothing is buffered twice");
        assert_eq!(output.stderr, b"err\n", "stderr is still collected");
        assert_eq!(seen, b"one\ntwo\n");
    }

    #[test]
    fn progress_segments_split_on_carriage_returns() {
        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let sink = seen.clone();
        let mut run = shell(
            r"printf 'Receiving objects:  50%% (1/2)\rReceiving objects: 100%% (2/2), done.\nnot progress\n' >&2",
        );
        run.on_progress = Some(Box::new(move |progress: Progress| {
            sink.borrow_mut().push((progress.done, progress.finished));
        }));
        let output = run.run_streaming(&Interrupt::new(), None).unwrap();
        assert!(output.success());
        assert_eq!(*seen.borrow(), vec![(1, false), (2, true)]);
        assert!(output.stderr.ends_with(b"not progress\n"));
    }

    #[test]
    fn a_stderr_report_settles_progress_and_hides_credentials() {
        use std::os::unix::process::ExitStatusExt as _;
        let output = Output {
            command: "git pull".to_owned(),
            status: ExitStatus::from_raw(256),
            stdout: Vec::new(),
            stderr: b"From https://user:s3cret@example.com/o/r\n\
                Receiving objects:  50% (1/2)\rReceiving objects: 100% (2/2), done.\n\
                Unpacking objects: 100% (2/2)\r\n\
                merge commits need a ticket number\n"
                .to_vec(),
        };
        assert_eq!(
            output.stderr_report(),
            "From https://***@example.com/o/r\n\
             Receiving objects: 100% (2/2), done.\n\
             Unpacking objects: 100% (2/2)\n\
             merge commits need a ticket number"
        );
    }
}
