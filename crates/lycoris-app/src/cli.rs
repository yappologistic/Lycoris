//! The command-line interface: flags that answer and exit (`--version`,
//! `--help`), argument parsing ([`Command`], [`parse`]) and routing ([`route`]).
//!
//! `main` checks [`request`] right after the helper modes (git and ssh never pass these flags)
//! and before logging, settings or GPUI, so `--version` and `--help` never start the app or
//! open a window. Every other launch passes its arguments and working directory into
//! [`crate::single_instance`] (a second launch hands over and exits within 50 ms) and routes
//! the parsed [`Command`] through [`route`].

mod open_url;
mod parse;
pub(crate) mod route;

use std::ffi::OsString;
use std::path::Path;

use gpui::App;
use lycoris_state::NewNotice;

pub use open_url::{OpenGitHubUrl, OpenUrlDialog, open as open_github_url_dialog};
pub use parse::{Command, ParseError, Target, parse, parse_strings};
pub use route::{open_github_url, route};

/// Registers the CLI/URL palette commands ("Open GitHub URL…").
pub(crate) fn init(cx: &mut App) {
    open_url::init(cx);
}

/// A flag that prints something and exits.
#[derive(Debug, PartialEq, Eq)]
pub enum Request {
    /// `--version` or `-V`: the version line.
    Version,
    /// `--help` or `-h`: the usage.
    Help,
}

/// The request among `args` (the arguments after the program name), if any; the first such
/// flag wins. Stops scanning after `--`.
pub fn request(args: &[OsString]) -> Option<Request> {
    args.iter()
        .take_while(|arg| *arg != "--")
        .find_map(|arg| match arg.to_str()? {
            "--version" | "-V" => Some(Request::Version),
            "--help" | "-h" => Some(Request::Help),
            _ => None,
        })
}

/// What `request` prints, ending in a newline.
pub fn text(request: &Request) -> String {
    let version = format!("lycoris {}\n", env!("CARGO_PKG_VERSION"));
    match request {
        Request::Version => version,
        Request::Help => format!("{version}{HELP}"),
    }
}

/// Parses `args` (UTF-8 strings from [`crate::single_instance::Raise`]) relative to `cwd` and
/// routes the resulting [`Command`]. Unknown options are logged rather than failing the launch
/// so desktop-launcher flags still raise the window; malformed subcommands post a warning.
pub fn route_args(args: &[String], cwd: Option<&Path>, cx: &mut App) {
    match parse_strings(args, cwd) {
        Ok(command) => route(command, cx),
        Err(ParseError::UnknownOption(option)) => {
            tracing::debug!(%option, "ignoring unrecognised command-line option");
        }
        Err(error) => {
            tracing::warn!(%error, "could not parse command-line arguments");
            crate::notices::post(NewNotice::warning(error.to_string()), cx);
        }
    }
}

/// Parses OS arguments from a cold launch relative to `cwd` and routes the resulting
/// [`Command`].
pub fn route_os_args(args: &[OsString], cwd: Option<&Path>, cx: &mut App) {
    let strings: Vec<String> = args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    route_args(&strings, cwd, cx);
}

/// The usage, after the version line.
const HELP: &str = "\
A desktop app for git and GitHub.

Usage:
  lycoris [options] [path | github-url]
  lycoris clone <url|owner/repo> [--branch <name>] [dir]
  lycoris pr <number|url>
  lycoris issue <number|url>

Commands:
  [path]                          Open or add the repository containing path; a file path
                                  opens in the Code screen
  <github-url>                    Open a GitHub pull request, issue, run, commit or file
  clone <url|owner/repo> [dir]    Clone a repository (use --branch / -b to pick a branch)
  pr <number|url>                 Open pull request <number> of the current directory's repo
  issue <number|url>              Open issue <number> of the current directory's repo

Options:
  -h, --help                      Print this help and exit
  -V, --version                   Print the version and exit
      --exit-after-first-frame    Start, print the startup timings once the first frame is
                                  drawn, and quit
      --measure-idle <seconds>    Start, stay idle for <seconds>, print the CPU and memory
                                  used, and quit
      --measure-frames <seconds>  Start, record for <seconds> while you use the window,
                                  print the draw times and input latencies (median, p99,
                                  worst), and quit; needs a build with --features profiler
      --background                Start without a window (what the login autostart entry
                                  runs); only while \"Keep running after the window
                                  closes\" is on in Settings, otherwise the window opens

Environment:
  LYCORIS_LOG    What to log, as a tracing filter (\"info\", \"lycoris_github=debug\")
";

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    #[test]
    fn version_and_help_are_answered_and_other_arguments_start_the_app() {
        assert_eq!(request(&args(&["--version"])), Some(Request::Version));
        assert_eq!(request(&args(&["-V"])), Some(Request::Version));
        assert_eq!(request(&args(&["--help"])), Some(Request::Help));
        assert_eq!(request(&args(&["-h"])), Some(Request::Help));
        assert_eq!(
            request(&args(&["--measure-idle", "5", "--help"])),
            Some(Request::Help),
            "anywhere among the arguments"
        );
        assert_eq!(
            request(&args(&["--", "--help"])),
            None,
            "arguments after -- are literal"
        );
        assert_eq!(request(&args(&[])), None);
        assert_eq!(request(&args(&["--exit-after-first-frame"])), None);
        assert_eq!(request(&args(&["--background"])), None, "it starts the app");
    }

    #[test]
    fn the_version_line_leads_both_answers() {
        let version = format!("lycoris {}\n", env!("CARGO_PKG_VERSION"));
        assert_eq!(text(&Request::Version), version);
        let help = text(&Request::Help);
        assert!(help.starts_with(&version), "{help}");
        for flag in [
            "--help",
            "--version",
            "--exit-after-first-frame",
            "--measure-idle",
            crate::background::BACKGROUND_FLAG,
        ] {
            assert!(help.contains(flag), "the help lists {flag}");
        }
    }

    #[test]
    fn help_lists_every_command_and_option() {
        let expected = "\
A desktop app for git and GitHub.

Usage:
  lycoris [options] [path | github-url]
  lycoris clone <url|owner/repo> [--branch <name>] [dir]
  lycoris pr <number|url>
  lycoris issue <number|url>

Commands:
  [path]                          Open or add the repository containing path; a file path
                                  opens in the Code screen
  <github-url>                    Open a GitHub pull request, issue, run, commit or file
  clone <url|owner/repo> [dir]    Clone a repository (use --branch / -b to pick a branch)
  pr <number|url>                 Open pull request <number> of the current directory's repo
  issue <number|url>              Open issue <number> of the current directory's repo

Options:
  -h, --help                      Print this help and exit
  -V, --version                   Print the version and exit
      --exit-after-first-frame    Start, print the startup timings once the first frame is
                                  drawn, and quit
      --measure-idle <seconds>    Start, stay idle for <seconds>, print the CPU and memory
                                  used, and quit
      --measure-frames <seconds>  Start, record for <seconds> while you use the window,
                                  print the draw times and input latencies (median, p99,
                                  worst), and quit; needs a build with --features profiler
      --background                Start without a window (what the login autostart entry
                                  runs); only while \"Keep running after the window
                                  closes\" is on in Settings, otherwise the window opens

Environment:
  LYCORIS_LOG    What to log, as a tracing filter (\"info\", \"lycoris_github=debug\")
";
        assert_eq!(HELP, expected);
    }
}
