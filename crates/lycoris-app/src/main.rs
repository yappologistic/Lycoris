//! The `lycoris` executable: the app, a helper for the git and ssh it runs (`helper`), the
//! answer to `--version` and `--help` (`cli`), or a second launch that hands over to the
//! running instance and exits (`lycoris_app::single_instance`).
//!
//! Inside the GPUI application `main` calls two functions: `lycoris_app::init` and
//! `lycoris_app::launch::start` (the session's services, the window, the command line).
//!
//! A launch whose display cannot be reached prints why on one line and exits with a failure
//! status (`lycoris_app::DisplayEnvironment`).

mod helper;

use std::process::ExitCode;

use lycoris_app::cli;
use lycoris_app::launch::{Desktop, Launch};
use lycoris_app::single_instance;
use lycoris_app::{DisplayEnvironment, Measurement, Startup, Timeline};
use lycoris_git::credential::IpcEndpoint;
use lycoris_theme::Assets;

fn main() -> ExitCode {
    let timeline = Timeline::start();
    // Helper modes come first: git and ssh wait on them, so they skip all app start-up work.
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let endpoint = ipc_endpoint();
    if let Some(mode) = helper::mode(&args, endpoint.is_some()) {
        return helper::run(&mode, endpoint.as_ref());
    }
    if let Some(request) = cli::request(&args) {
        print_answer(&cli::text(&request));
        return ExitCode::SUCCESS;
    }
    // One instance per user and profile: a second launch hands over and exits before
    // anything starts. The primary listens from here on; the guard holds its lock until
    // `main` returns, after the app has quit.
    let cwd = std::env::current_dir().ok();
    let paths = lycoris_store::Paths::from_env();
    let mut guard = match single_instance::start_in(
        paths.as_ref().ok(),
        &args,
        activation_token(),
        cwd.clone(),
    ) {
        single_instance::Launch::HandedOff => {
            if !args
                .iter()
                .any(|arg| arg == lycoris_app::background::BACKGROUND_FLAG)
            {
                print_answer("Opened in the running Lycoris.\n");
            }
            return ExitCode::SUCCESS;
        }
        single_instance::Launch::Run(guard) => guard,
    };
    // Only the instance that shows the window needs a display. GPUI would panic on one it
    // cannot reach; say why instead, before a log file is rotated for a run that never was.
    let display = display_environment();
    if let Some(problem) = display.problem() {
        print_error(&problem);
        return ExitCode::FAILURE;
    }

    let mut startup = Startup::prepare(paths);
    lycoris_app::init_logging(log_filter().as_deref(), startup.log_file.take());
    install_panic_hook();
    startup.log_problems();
    if display.names_no_display() {
        tracing::warn!("neither WAYLAND_DISPLAY nor DISPLAY is set; running without a window");
    }
    if let Some(reason) = guard.unguarded_reason() {
        tracing::warn!("{reason}");
    }
    let handoffs = guard.take_handoffs();
    let measurement = match Measurement::from_args(&args) {
        Ok(measurement) => measurement,
        Err(message) => {
            tracing::error!("{message}");
            return ExitCode::FAILURE;
        }
    };
    let services = match lycoris_app::AppServices::desktop(startup.paths) {
        Ok(services) => services,
        Err(error) => {
            tracing::error!(%error, "no directory can hold the app database; cannot start");
            return ExitCode::FAILURE;
        }
    };
    gpui_platform::application()
        .with_assets(Assets)
        .run(move |cx| {
            lycoris_app::init(services, cx);
            lycoris_app::launch::start(
                Launch {
                    args: &args,
                    cwd: cwd.as_deref(),
                    handoffs,
                    timeline: &timeline,
                    measurement,
                    report: Box::new(|report| print_report(&report)),
                },
                Desktop::session(),
                cx,
            );
            lycoris_app::maintenance::prune_kept_refs_later(cx);
            lycoris_app::maintenance::evict_cache_daily(cx);
        });
    // Only now, with the app gone, may the next launch become the primary.
    drop(guard);
    ExitCode::SUCCESS
}

/// The socket and nonce of the Lycoris operation that started this process, when it was one.
#[expect(
    clippy::disallowed_methods,
    reason = "main is the one place that reads the environment"
)]
fn ipc_endpoint() -> Option<IpcEndpoint> {
    let socket = std::env::var_os("LYCORIS_IPC").filter(|socket| !socket.is_empty())?;
    Some(IpcEndpoint {
        socket: socket.into(),
        nonce: std::env::var("LYCORIS_IPC_NONCE").unwrap_or_default(),
    })
}

/// The activation token the desktop gave this launch (Wayland), handed to the running
/// instance by a second launch.
#[expect(
    clippy::disallowed_methods,
    reason = "main is the one place that reads the environment"
)]
fn activation_token() -> Option<String> {
    std::env::var("XDG_ACTIVATION_TOKEN").ok()
}

#[expect(
    clippy::disallowed_methods,
    reason = "main is the one place that reads the environment"
)]
fn log_filter() -> Option<String> {
    std::env::var("LYCORIS_LOG").ok()
}

/// The display server this launch was told to use.
#[expect(
    clippy::disallowed_methods,
    reason = "main is the one place that reads the environment"
)]
fn display_environment() -> DisplayEnvironment {
    DisplayEnvironment {
        wayland_display: std::env::var_os("WAYLAND_DISPLAY"),
        wayland_socket: std::env::var_os("WAYLAND_SOCKET"),
        x11_display: std::env::var_os("DISPLAY"),
        xdg_runtime_dir: std::env::var_os("XDG_RUNTIME_DIR"),
    }
}

/// Prints why the app cannot start, as `lycoris: <problem>` on stderr.
#[expect(
    clippy::print_stderr,
    reason = "a launch that cannot start says why where it was started"
)]
fn print_error(problem: &str) {
    eprintln!("lycoris: {problem}");
}

/// Prints a measurement's report: the reason `--exit-after-first-frame` and
/// `--measure-idle` exist.
#[expect(
    clippy::print_stdout,
    reason = "the measurement flags print their result"
)]
fn print_report(report: &str) {
    println!("{report}");
}

/// Prints the answer to `--version` or `--help`.
#[expect(
    clippy::print_stdout,
    reason = "--version and --help print their answer"
)]
fn print_answer(answer: &str) {
    print!("{answer}");
}

/// Logs panics through `tracing` before the default hook runs (release builds then abort).
fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let backtrace = std::backtrace::Backtrace::force_capture();
        tracing::error!(%info, %backtrace, "panic");
        default_hook(info);
    }));
}
