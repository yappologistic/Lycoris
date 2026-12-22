//! The process runner: the only place in the application that spawns processes.
//!
//! [`GitCommand`] runs git and [`ToolCommand`] runs everything else (`gh`, `git-lfs`, editors,
//! terminals). Both apply the environment discipline of [`GitEnv`], start the child in its own
//! process group, drain stdout and stderr concurrently, report progress through a callback,
//! record a `tracing` span with a redacted command line, and cancel through an [`Interrupt`]
//! (SIGTERM to the process group, then SIGKILL after 5 s). Every finished command also goes
//! into the in-memory [`CommandLog`] (the same redacted line, its duration and exit code).
//!
//! The child keeps Lycoris's session and controlling terminal: starting a new session needs
//! `setsid`, which std offers only unstably and otherwise requires `unsafe`. The
//! environment makes a terminal irrelevant instead: stdin is null, `GIT_TERMINAL_PROMPT=0`,
//! and the credential layer sets `SSH_ASKPASS_REQUIRE=force`.

mod command_log;
mod env;
mod git;
mod interrupt;
mod login_env;
mod output_tail;
mod progress;
mod redact;
mod runner;
mod tool;
mod version;

pub use command_log::{COMMAND_LOG_CAPACITY, CommandLog, LoggedCommand, command_log};
pub use env::GitEnv;
pub(crate) use env::GixConfigFiles;
pub use git::GitCommand;
pub use interrupt::{Interrupt, InterruptOnDrop};
pub use login_env::{LoginShell, READ_LIMIT as LOGIN_SHELL_READ_LIMIT};
pub use output_tail::OutputTail;
pub use progress::{Progress, parse_progress};
pub use runner::{Output, STDERR_KEPT_HEAD, STDERR_KEPT_TAIL};
pub use tool::ToolCommand;
pub use version::{GitVersion, MIN_GIT, git_version};
