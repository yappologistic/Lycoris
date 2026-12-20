//! Logging setup: the log file, stderr in debug builds, and the `LYCORIS_LOG` filter.
//!
//! Every run writes `$XDG_STATE_HOME/lycoris/logs/lycoris.log`; the previous run's log is
//! kept as `lycoris.log.1` ([`lycoris_store::rotate_log`]). Debug builds also print to
//! stderr. When the log file cannot be opened (no state directory, unwritable folder),
//! logging falls back to stderr in every build, so nothing is lost silently.

use std::fs::File;

use anyhow::Context as _;
use lycoris_store::Paths;
use tracing_subscriber::{
    filter::Targets, layer::SubscriberExt as _, util::SubscriberInitExt as _,
};

/// The filter used when none is given or the given one does not parse.
const DEFAULT_FILTER: &str = "info";

/// Rotates the previous run's log and opens the fresh log file for this run.
pub fn open_log_file(paths: &Paths) -> anyhow::Result<File> {
    let path = lycoris_store::rotate_log(paths).context("cannot rotate the log files")?;
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .with_context(|| format!("cannot open {}", path.display()))
}

/// Installs the global `tracing` subscriber, filtered by `filter` (the `LYCORIS_LOG` syntax,
/// for example `lycoris_git=debug,info`). Lines go to `log_file` when there is one, and to
/// stderr in debug builds or when there is no log file. GPUI's `log` records are forwarded
/// into the same subscriber. Call it once, first thing in `main`.
pub fn init_logging(filter: Option<&str>, log_file: Option<File>) {
    let (targets, invalid) = match filter.map(str::parse::<Targets>) {
        Some(Ok(targets)) => (targets, None),
        Some(Err(error)) => (default_targets(), Some(error)),
        None => (default_targets(), None),
    };
    let to_stderr = cfg!(debug_assertions) || log_file.is_none();
    let file_layer = log_file.map(|file| {
        tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .with_writer(file)
    });
    let stderr_layer =
        to_stderr.then(|| tracing_subscriber::fmt::layer().with_writer(std::io::stderr));
    let installed = tracing_subscriber::registry()
        .with(file_layer)
        .with(stderr_layer)
        .with(targets)
        .try_init();
    if let Err(error) = installed {
        tracing::warn!(%error, "a logger was already installed");
    }
    if let Some(error) = invalid {
        tracing::warn!(%error, "LYCORIS_LOG is not a valid filter; using {DEFAULT_FILTER:?}");
    }
}

fn default_targets() -> Targets {
    Targets::new().with_default(tracing::Level::INFO)
}
