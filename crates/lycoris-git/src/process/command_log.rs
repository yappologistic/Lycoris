//! The command log: the last commands the process runner ran, for "Show git commands" in the
//! task centre.
//!
//! [`GitCommand::run`](super::GitCommand::run) and [`ToolCommand::run`](super::ToolCommand::run)
//! record every command when it ends: its command line exactly as the runner logs it, which
//! is already redacted (`redact::command_line`: the password part of a URL and the value of an
//! `extraheader` setting are `***`), how long it ran and its exit code. Nothing else is kept:
//! no output, no environment, no working directory.
//!
//! The log is a ring of [`COMMAND_LOG_CAPACITY`] entries in memory. Recording takes a mutex
//! for one push (and one pop once full): no allocation beyond the line itself, no I/O, never
//! a wait on anything slow, so it is safe on every thread that runs a command. The log is
//! never written to disk and is gone when the process ends.
//!
//! [`command_log`] is the process-wide log the runner records into; tests of the ring itself
//! build their own [`CommandLog`].

use std::collections::VecDeque;
use std::time::Duration;

use parking_lot::{Mutex, MutexGuard, const_mutex};

/// How many commands the log keeps; older ones are dropped.
pub const COMMAND_LOG_CAPACITY: usize = 200;

/// One finished command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoggedCommand {
    /// Its position since the process started, from 1. Two entries never share one, so a
    /// reader can tell what is new.
    pub sequence: u64,
    /// The program and its arguments, with secrets hidden.
    pub line: String,
    /// How long it ran.
    pub duration: Duration,
    /// Its exit code; `None` when it did not exit by itself (it could not start, was
    /// cancelled, timed out or was killed by a signal).
    pub exit_code: Option<i32>,
}

/// A ring of the most recent commands. All methods take `&self` and may be called from any
/// thread.
#[derive(Debug)]
pub struct CommandLog {
    inner: Mutex<Ring>,
}

#[derive(Debug)]
struct Ring {
    entries: VecDeque<LoggedCommand>,
    capacity: usize,
    recorded: u64,
}

impl CommandLog {
    /// An empty log that keeps the last `capacity` commands.
    pub const fn new(capacity: usize) -> CommandLog {
        CommandLog {
            inner: const_mutex(Ring {
                entries: VecDeque::new(),
                capacity,
                recorded: 0,
            }),
        }
    }

    /// Adds a finished command, dropping the oldest once the log is full. `line` must already
    /// be redacted. O(1).
    pub fn record(&self, line: &str, duration: Duration, exit_code: Option<i32>) {
        let mut ring = self.lock();
        if ring.capacity == 0 {
            return;
        }
        if ring.entries.len() == ring.capacity {
            ring.entries.pop_front();
        }
        ring.recorded += 1;
        let sequence = ring.recorded;
        ring.entries.push_back(LoggedCommand {
            sequence,
            line: line.to_owned(),
            duration,
            exit_code,
        });
    }

    /// The commands kept, oldest first.
    pub fn entries(&self) -> Vec<LoggedCommand> {
        self.lock().entries.iter().cloned().collect()
    }

    /// How many commands were ever recorded (the newest entry's `sequence`). Cheap: compare
    /// it with the last value seen to know whether [`entries`](Self::entries) changed.
    pub fn recorded(&self) -> u64 {
        self.lock().recorded
    }

    fn lock(&self) -> MutexGuard<'_, Ring> {
        self.inner.lock()
    }
}

/// The log every command of this process is recorded in.
pub fn command_log() -> &'static CommandLog {
    static LOG: CommandLog = CommandLog::new(COMMAND_LOG_CAPACITY);
    &LOG
}

/// Records how a run of the redacted command `line` ended in the process-wide log: its exit
/// code when it exited, none when it did not complete.
pub(super) fn record_result(
    line: &str,
    duration: Duration,
    result: &Result<super::Output, crate::GitError>,
) {
    let exit_code = result.as_ref().ok().and_then(super::Output::code);
    command_log().record(line, duration, exit_code);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_log_keeps_the_newest_commands_in_order() {
        let log = CommandLog::new(3);
        assert_eq!(log.entries(), [] as [LoggedCommand; 0]);
        assert_eq!(log.recorded(), 0);
        for index in 1..=5_u64 {
            log.record(
                &format!("git step-{index}"),
                Duration::from_millis(index),
                (index % 2 == 0).then_some(0),
            );
        }
        let entries = log.entries();
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.line.as_str())
                .collect::<Vec<_>>(),
            ["git step-3", "git step-4", "git step-5"]
        );
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.sequence)
                .collect::<Vec<_>>(),
            [3, 4, 5]
        );
        assert_eq!(entries[1].duration, Duration::from_millis(4));
        assert_eq!(entries[1].exit_code, Some(0));
        assert_eq!(entries[2].exit_code, None);
        assert_eq!(log.recorded(), 5);
    }

    #[test]
    fn the_shared_log_keeps_two_hundred_commands() {
        assert_eq!(COMMAND_LOG_CAPACITY, 200);
        let log = CommandLog::new(COMMAND_LOG_CAPACITY);
        for index in 0..COMMAND_LOG_CAPACITY + 50 {
            log.record(&format!("git {index}"), Duration::ZERO, Some(0));
        }
        let entries = log.entries();
        assert_eq!(entries.len(), COMMAND_LOG_CAPACITY);
        assert_eq!(entries[0].line, "git 50");
    }
}
