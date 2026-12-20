//! Command-line argument parsing.
//!
//! Turns the arguments after the program name into a [`Command`], resolving relative paths
//! against the launch's working directory (`cwd`). App-level flags (`--background`,
//! `--exit-after-first-frame`, `--measure-idle`, `--measure-frames`) are skipped here because
//! startup handles them directly.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use crate::background::BACKGROUND_FLAG;

/// What `lycoris pr` or `lycoris issue` points at: a number in the current directory's
/// repository, or a full GitHub URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// A pull request or issue number (`12` or `#12`, always positive).
    Number(u64),
    /// A GitHub web address (`https://…` or `http://…`).
    Url(String),
}

/// An action asked for on the command line.
///
/// Both a cold start (`main`) and a second launch handing over through [`crate::single_instance`]
/// parse their arguments into a `Command` and pass it to [`super::route`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// No target was given: just open or raise the window.
    None,
    /// Open or add the repository containing this path; if it names a file, open that file in
    /// the Code screen.
    OpenPath(PathBuf),
    /// Clone `target` (`owner/repo` or a URL) into `dest` (default: the configured clone folder),
    /// optionally checking out `branch`.
    Clone {
        /// A repository URL or `owner/repo` shorthand.
        target: String,
        /// Optional branch name (`--branch` / `-b`).
        branch: Option<String>,
        /// Optional destination directory (resolved against `cwd` when relative).
        dest: Option<PathBuf>,
    },
    /// Open pull request `target`, resolving a bare number against the repository containing
    /// `cwd`.
    PullRequest {
        /// The pull request number or URL.
        target: Target,
        /// The launch's working directory, for resolving a bare number.
        cwd: Option<PathBuf>,
    },
    /// Open issue `target`, resolving a bare number against the repository containing `cwd`.
    Issue {
        /// The issue number or URL.
        target: Target,
        /// The launch's working directory, for resolving a bare number.
        cwd: Option<PathBuf>,
    },
    /// Open a GitHub URL (or another web URL) in Lycoris, falling back to the browser.
    OpenUrl(String),
}

/// Why a command line could not be turned into a [`Command`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    /// An option that is not recognized.
    #[error("unknown option {0:?}")]
    UnknownOption(String),
    /// A flag or subcommand is missing its required value.
    #[error("{0}")]
    MissingValue(&'static str),
    /// A subcommand received a value it could not understand.
    #[error("{0}")]
    InvalidValue(String),
    /// More positional arguments were given than the command accepts.
    #[error("unexpected argument {0:?}")]
    UnexpectedArgument(String),
}

/// Parses `args` (the arguments after the program name) into a [`Command`], resolving relative
/// paths against `cwd`.
pub fn parse(args: &[OsString], cwd: Option<&Path>) -> Result<Command, ParseError> {
    let strings: Vec<String> = args
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    parse_strings(&strings, cwd)
}

/// Parses UTF-8 `args` (as carried by [`crate::single_instance::Raise`]) into a [`Command`],
/// resolving relative paths against `cwd`.
pub fn parse_strings(args: &[String], cwd: Option<&Path>) -> Result<Command, ParseError> {
    let filtered = strip_app_flags(args);
    let Some((first, rest)) = filtered.split_first() else {
        return Ok(Command::None);
    };
    if first == "--" {
        return parse_positional_after_dash(rest, cwd);
    }
    match first.as_str() {
        "clone" => parse_clone(rest, cwd),
        "pr" => parse_item(rest, cwd, false),
        "issue" => parse_item(rest, cwd, true),
        arg if arg.starts_with('-') => Err(ParseError::UnknownOption(arg.to_owned())),
        arg if is_http_url(arg) => {
            if let Some(extra) = rest.first() {
                return Err(ParseError::UnexpectedArgument(extra.clone()));
            }
            Ok(Command::OpenUrl(arg.to_owned()))
        }
        arg => {
            if let Some(extra) = rest.first() {
                return Err(ParseError::UnexpectedArgument(extra.clone()));
            }
            Ok(Command::OpenPath(resolve_path(arg, cwd)))
        }
    }
}

/// Drops startup/measurement flags (`--background`, `--exit-after-first-frame`,
/// `--measure-idle <n>`, `--measure-frames <n>`) that appear before `--`, keeping every other
/// argument in order.
fn strip_app_flags(args: &[String]) -> Vec<String> {
    let mut kept = Vec::with_capacity(args.len());
    let mut index = 0;
    let mut after_dash = false;
    while let Some(arg) = args.get(index) {
        if after_dash {
            kept.push(arg.clone());
            index += 1;
            continue;
        }
        match arg.as_str() {
            "--" => {
                after_dash = true;
                kept.push(arg.clone());
                index += 1;
            }
            BACKGROUND_FLAG | "--exit-after-first-frame" => {
                index += 1;
            }
            "--measure-idle" | "--measure-frames" => {
                // Skip the flag and its value when present.
                index += if index + 1 < args.len() { 2 } else { 1 };
            }
            other
                if other.starts_with("--measure-idle=")
                    || other.starts_with("--measure-frames=") =>
            {
                index += 1;
            }
            _ => {
                kept.push(arg.clone());
                index += 1;
            }
        }
    }
    kept
}

/// Parses arguments after a leading `--`: treats the first argument literally as a URL or path.
fn parse_positional_after_dash(rest: &[String], cwd: Option<&Path>) -> Result<Command, ParseError> {
    let Some((first, extra)) = rest.split_first() else {
        return Ok(Command::None);
    };
    if let Some(extra) = extra.first() {
        return Err(ParseError::UnexpectedArgument(extra.clone()));
    }
    if is_http_url(first) {
        Ok(Command::OpenUrl(first.clone()))
    } else {
        Ok(Command::OpenPath(resolve_path(first, cwd)))
    }
}

/// Parses `lycoris clone <url|owner/repo> [--branch|-b <branch>] [dir]`.
fn parse_clone(args: &[String], cwd: Option<&Path>) -> Result<Command, ParseError> {
    let mut branch: Option<String> = None;
    let mut positional: Vec<String> = Vec::new();
    let mut index = 0;
    let mut after_dash = false;
    while let Some(arg) = args.get(index) {
        if !after_dash {
            match arg.as_str() {
                "--" => {
                    after_dash = true;
                    index += 1;
                    continue;
                }
                "-b" | "--branch" => {
                    let value = args
                        .get(index + 1)
                        .filter(|v| !v.is_empty())
                        .ok_or(ParseError::MissingValue("--branch needs a branch name"))?;
                    branch = Some(value.clone());
                    index += 2;
                    continue;
                }
                other if other.starts_with("--branch=") => {
                    let value = other.trim_start_matches("--branch=");
                    if value.is_empty() {
                        return Err(ParseError::MissingValue("--branch needs a branch name"));
                    }
                    branch = Some(value.to_owned());
                    index += 1;
                    continue;
                }
                other if other.starts_with('-') => {
                    return Err(ParseError::UnknownOption(other.to_owned()));
                }
                _ => {}
            }
        }
        positional.push(arg.clone());
        index += 1;
    }
    let mut iter = positional.into_iter();
    let target = iter
        .next()
        .ok_or(ParseError::MissingValue("clone needs a URL or owner/repo"))?;
    let dest = iter.next().map(|dir| resolve_path(&dir, cwd));
    if let Some(extra) = iter.next() {
        return Err(ParseError::UnexpectedArgument(extra));
    }
    Ok(Command::Clone {
        target,
        branch,
        dest,
    })
}

/// Parses `lycoris pr <n|url>` and `lycoris issue <n|url>`.
fn parse_item(args: &[String], cwd: Option<&Path>, is_issue: bool) -> Result<Command, ParseError> {
    let kind = if is_issue { "issue" } else { "pr" };
    let (Some(raw), extra) = (args.first(), args.get(1)) else {
        return Err(ParseError::MissingValue(if is_issue {
            "issue needs a number or URL"
        } else {
            "pr needs a number or URL"
        }));
    };
    if let Some(extra) = extra {
        return Err(ParseError::UnexpectedArgument(extra.clone()));
    }
    let target = if is_http_url(raw) {
        Target::Url(raw.clone())
    } else {
        let digits = raw.strip_prefix('#').unwrap_or(raw);
        let number = digits
            .parse::<u64>()
            .ok()
            .filter(|&number| number > 0)
            .ok_or_else(|| {
                ParseError::InvalidValue(format!(
                    "{kind} expects a positive number or URL, got {raw:?}"
                ))
            })?;
        Target::Number(number)
    };
    let cwd = cwd.map(Path::to_path_buf);
    Ok(if is_issue {
        Command::Issue { target, cwd }
    } else {
        Command::PullRequest { target, cwd }
    })
}

/// Whether `text` begins with an HTTP or HTTPS scheme.
fn is_http_url(text: &str) -> bool {
    let trimmed = text.trim();
    trimmed.starts_with("https://") || trimmed.starts_with("http://")
}

/// Turns `raw` into a path: a relative one is joined onto `cwd` when given, and `.` and `..`
/// are resolved ([`normalize`]), so `.` is `cwd` itself and `../other` typed inside a
/// repository names its sibling, not something inside that repository. Without a `cwd` a
/// relative path is kept as typed.
fn resolve_path(raw: &str, cwd: Option<&Path>) -> PathBuf {
    let path = Path::new(raw);
    if path.is_absolute() {
        return normalize(path);
    }
    match cwd {
        Some(base) => normalize(&base.join(path)),
        None => path.to_path_buf(),
    }
}

/// `path` without its `.` components and with each `..` taking back the component before
/// it. Resolved by the path's text alone, as a shell resolves `cd ..`: no file system access
/// (routing runs on the UI thread), and a symbolic link is not followed. Nothing is above
/// the root, and a relative path keeps the leading `..` it cannot resolve.
pub(super) fn normalize(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match normalized.components().next_back() {
                Some(Component::Normal(_)) => {
                    normalized.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                Some(Component::ParentDir | Component::CurDir) | None => normalized.push(".."),
            },
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn empty_and_app_flags_produce_none() {
        let cwd = Path::new("/work/repo");
        assert_eq!(parse_strings(&[], Some(cwd)), Ok(Command::None));
        assert_eq!(
            parse_strings(&strings(&["--background"]), Some(cwd)),
            Ok(Command::None)
        );
        assert_eq!(
            parse_strings(&strings(&["--measure-idle", "5"]), Some(cwd)),
            Ok(Command::None)
        );
        assert_eq!(
            parse_strings(&strings(&["--exit-after-first-frame"]), Some(cwd)),
            Ok(Command::None)
        );
    }

    #[test]
    fn paths_resolve_against_cwd_and_dot_is_cwd() {
        let cwd = Path::new("/work/repo");
        assert_eq!(
            parse_strings(&strings(&["."]), Some(cwd)),
            Ok(Command::OpenPath(PathBuf::from("/work/repo")))
        );
        assert_eq!(
            parse_strings(&strings(&["src/main.rs"]), Some(cwd)),
            Ok(Command::OpenPath(PathBuf::from("/work/repo/src/main.rs")))
        );
        assert_eq!(
            parse_strings(&strings(&["/abs/path"]), Some(cwd)),
            Ok(Command::OpenPath(PathBuf::from("/abs/path")))
        );
        assert_eq!(
            parse_strings(&strings(&["--", "-weird-folder"]), Some(cwd)),
            Ok(Command::OpenPath(PathBuf::from("/work/repo/-weird-folder")))
        );
    }

    #[test]
    fn clone_accepts_shorthand_urls_branch_and_dir() {
        let cwd = Path::new("/work");
        assert_eq!(
            parse_strings(&strings(&["clone", "ada/widgets"]), Some(cwd)),
            Ok(Command::Clone {
                target: "ada/widgets".into(),
                branch: None,
                dest: None,
            })
        );
        assert_eq!(
            parse_strings(
                &strings(&[
                    "clone",
                    "https://github.com/ada/widgets.git",
                    "--branch",
                    "dev",
                    "here"
                ]),
                Some(cwd)
            ),
            Ok(Command::Clone {
                target: "https://github.com/ada/widgets.git".into(),
                branch: Some("dev".into()),
                dest: Some(PathBuf::from("/work/here")),
            })
        );
        assert_eq!(
            parse_strings(
                &strings(&["clone", "-b", "main", "ada/widgets", "/tmp/w"]),
                Some(cwd)
            ),
            Ok(Command::Clone {
                target: "ada/widgets".into(),
                branch: Some("main".into()),
                dest: Some(PathBuf::from("/tmp/w")),
            })
        );
        assert_eq!(
            parse_strings(
                &strings(&["clone", "--branch=fix", "ada/widgets"]),
                Some(cwd)
            ),
            Ok(Command::Clone {
                target: "ada/widgets".into(),
                branch: Some("fix".into()),
                dest: None,
            })
        );
        assert!(parse_strings(&strings(&["clone"]), Some(cwd)).is_err());
        assert!(parse_strings(&strings(&["clone", "ada/w", "--branch"]), Some(cwd)).is_err());
    }

    #[test]
    fn pr_issue_and_urls_parse() {
        let cwd = Path::new("/work/repo");
        assert_eq!(
            parse_strings(&strings(&["pr", "12"]), Some(cwd)),
            Ok(Command::PullRequest {
                target: Target::Number(12),
                cwd: Some(PathBuf::from("/work/repo")),
            })
        );
        assert_eq!(
            parse_strings(&strings(&["pr", "#42"]), Some(cwd)),
            Ok(Command::PullRequest {
                target: Target::Number(42),
                cwd: Some(PathBuf::from("/work/repo")),
            })
        );
        assert_eq!(
            parse_strings(
                &strings(&["pr", "https://github.com/a/b/pull/9"]),
                Some(cwd)
            ),
            Ok(Command::PullRequest {
                target: Target::Url("https://github.com/a/b/pull/9".into()),
                cwd: Some(PathBuf::from("/work/repo")),
            })
        );
        assert_eq!(
            parse_strings(&strings(&["issue", "7"]), Some(cwd)),
            Ok(Command::Issue {
                target: Target::Number(7),
                cwd: Some(PathBuf::from("/work/repo")),
            })
        );
        assert_eq!(
            parse_strings(
                &strings(&["https://github.com/a/b/blob/main/src/lib.rs#L10"]),
                Some(cwd)
            ),
            Ok(Command::OpenUrl(
                "https://github.com/a/b/blob/main/src/lib.rs#L10".into()
            ))
        );
        assert!(parse_strings(&strings(&["pr", "0"]), Some(cwd)).is_err());
        assert!(parse_strings(&strings(&["pr", "abc"]), Some(cwd)).is_err());
        assert!(parse_strings(&strings(&["issue"]), Some(cwd)).is_err());
        assert!(matches!(
            parse_strings(&strings(&["--unknown"]), Some(cwd)),
            Err(ParseError::UnknownOption(_))
        ));
    }

    #[test]
    fn parent_components_are_resolved_before_routing() {
        let cwd = Path::new("/work/repo");
        let open = |raw: &str, cwd: Option<&Path>| parse_strings(&strings(&[raw]), cwd);
        assert_eq!(
            open("../other", Some(cwd)),
            Ok(Command::OpenPath(PathBuf::from("/work/other")))
        );
        assert_eq!(
            open("src/../a.txt", Some(cwd)),
            Ok(Command::OpenPath(PathBuf::from("/work/repo/a.txt")))
        );
        assert_eq!(
            open("/abs/x/../y/./z", Some(cwd)),
            Ok(Command::OpenPath(PathBuf::from("/abs/y/z")))
        );
        assert_eq!(
            open("../../../..", Some(cwd)),
            Ok(Command::OpenPath(PathBuf::from("/"))),
            "nothing is above the root"
        );
        assert_eq!(
            parse_strings(&strings(&["clone", "ada/widgets", "../w"]), Some(cwd)),
            Ok(Command::Clone {
                target: "ada/widgets".into(),
                branch: None,
                dest: Some(PathBuf::from("/work/w")),
            })
        );
        assert_eq!(
            open("../x", None),
            Ok(Command::OpenPath(PathBuf::from("../x"))),
            "without a working directory there is nothing to climb from"
        );
    }
}
