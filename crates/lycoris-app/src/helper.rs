//! Helper modes: the same executable is git's credential helper and the askpass
//! program for git and ssh while Lycoris runs a network operation.
//!
//! `main` calls [`mode`] first, before logging, settings, fonts or GPUI, so a helper invocation
//! costs a process start and one round trip over the operation's socket. The work itself is in
//! [`lycoris_git::credential`]; this module only reads argv, picks the mode and turns the result
//! into an exit status, with failures reported as one line on stderr.
//!
//! - `lycoris git-credential <get|store|erase>`: git runs this for hosts with a Lycoris account
//!   (it is configured per operation through `GIT_CONFIG_COUNT`, never in the user's config).
//! - `lycoris "<prompt>"`: git (`GIT_ASKPASS`) and ssh (`SSH_ASKPASS`) run this with the text to
//!   show; the answer goes to stdout.

use std::ffi::OsString;
use std::io::{self, Write as _};
use std::process::ExitCode;

use lycoris_git::credential::{IpcEndpoint, run_askpass, run_credential_helper};

/// What this invocation of the executable is for, when it is not the app.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    /// `git-credential <operation>`.
    Credential {
        /// `get`, `store`, `erase`, or an operation git adds later (ignored).
        operation: String,
    },
    /// Askpass with this prompt.
    Askpass {
        /// The prompt as git or ssh passed it.
        prompt: String,
    },
}

/// Picks the helper mode from the arguments after the program name. `in_operation` is whether
/// `LYCORIS_IPC` is set, which only Lycoris does, for the git and ssh it runs.
///
/// A single argument is a prompt inside an operation. Outside one it is still treated as a
/// prompt when it ends like one (`:` or `?`), so a stray askpass call fails clearly instead of
/// opening the app; any other arguments start the app.
pub(crate) fn mode(args: &[OsString], in_operation: bool) -> Option<Mode> {
    match args {
        [command, operation] if command == "git-credential" => Some(Mode::Credential {
            operation: operation.to_string_lossy().into_owned(),
        }),
        [prompt] if in_operation || looks_like_prompt(prompt) => Some(Mode::Askpass {
            prompt: prompt.to_string_lossy().into_owned(),
        }),
        _ => None,
    }
}

fn looks_like_prompt(argument: &OsString) -> bool {
    let text = argument.to_string_lossy();
    let text = text.trim_end();
    text.ends_with(':') || text.ends_with('?')
}

/// Runs `mode` against the operation's socket and returns the exit status for `main`.
pub(crate) fn run(mode: &Mode, endpoint: Option<&IpcEndpoint>) -> ExitCode {
    let result = match mode {
        Mode::Credential { operation } => run_credential_helper(
            operation,
            endpoint,
            &mut io::stdin().lock(),
            &mut io::stdout().lock(),
        )
        .map_err(|error| error.to_string()),
        Mode::Askpass { prompt } => match run_askpass(prompt, endpoint) {
            Ok(Some(answer)) => {
                let mut stdout = io::stdout().lock();
                writeln!(stdout, "{}", answer.expose())
                    .and_then(|()| stdout.flush())
                    .map_err(|error| format!("cannot write the answer: {error}"))
            }
            // Cancelled: no answer, and a failing status tells git or ssh to give up.
            Ok(None) => return ExitCode::FAILURE,
            Err(error) => Err(error.to_string()),
        },
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            // Nothing more can be reported if stderr is gone too.
            let _ = writeln!(io::stderr(), "lycoris: {message}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    #[test]
    fn git_credential_operations_are_helper_mode() {
        assert_eq!(
            mode(&args(&["git-credential", "get"]), true),
            Some(Mode::Credential {
                operation: "get".to_owned()
            })
        );
        assert_eq!(
            mode(&args(&["git-credential", "store"]), false),
            Some(Mode::Credential {
                operation: "store".to_owned()
            }),
            "without an operation the helper still runs, and reports the missing socket"
        );
    }

    #[test]
    fn one_argument_inside_an_operation_is_a_prompt() {
        assert_eq!(
            mode(&args(&["Enter PIN for authenticator"]), true),
            Some(Mode::Askpass {
                prompt: "Enter PIN for authenticator".to_owned()
            })
        );
    }

    #[test]
    fn outside_an_operation_only_prompt_shaped_arguments_are_prompts() {
        assert_eq!(
            mode(&args(&["Password for 'https://github.com': "]), false),
            Some(Mode::Askpass {
                prompt: "Password for 'https://github.com': ".to_owned()
            })
        );
        assert!(matches!(
            mode(
                &args(&["Are you sure you want to continue connecting (yes/no)? "]),
                false
            ),
            Some(Mode::Askpass { .. })
        ));
        assert_eq!(mode(&args(&["/home/someone/project"]), false), None);
        assert_eq!(mode(&args(&[]), false), None);
        assert_eq!(mode(&args(&[]), true), None);
    }
}
