//! Why a push was refused, classified from git's porcelain output and the remote's messages.
//!
//! Server-side refusals arrive as a porcelain line `!\t<src>:<dst>\t[remote rejected] (<reason>)`
//! plus `remote: ` lines on stderr; GitHub's own (GH006 protected branch, GH007 private email,
//! GH013 rulesets and push protection, the `workflow` scope) are recognised by the codes and
//! phrases GitHub prints. A local `pre-push` hook that fails prints no porcelain at all, only
//! its output and `error: failed to push some refs`.
//!
//! A push-protection report also names what was found: [`detected_secrets`] reads the secret
//! types, their places and the unblock links out of it.

/// Why the remote, or a local hook, refused a push.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RejectReason {
    /// The remote has commits the push would drop: fetch and integrate them first. Also a
    /// force push whose lease no longer holds (someone pushed since the last fetch).
    NonFastForward,
    /// A force push would replace commits the local branch never contained: someone else's
    /// work that only arrived by a fetch. Refused before git runs; pull them in first, or
    /// confirm replacing them ([`PushRequest::replace_unintegrated`](super::PushRequest)).
    Unintegrated {
        /// The commits the push would delete from the remote, newest first.
        commits: Vec<super::UnintegratedCommit>,
    },
    /// A protected branch or a ruleset refuses the update (GitHub GH006 or GH013).
    Protected {
        /// The remote's explanation, with the rules it names.
        message: String,
    },
    /// The token may not change workflow files (`.github/workflows/`): it lacks the `workflow`
    /// scope. Signing in again with that scope fixes it.
    WorkflowScope,
    /// Secret scanning found a secret in the pushed commits (GitHub push protection).
    PushProtection {
        /// The remote's report: the secret types, files, commits and the unblock links
        /// ([`detected_secrets`] reads them).
        message: String,
    },
    /// A pushed commit carries an email address the account keeps private, and the account
    /// blocks pushes that would publish it (GitHub GH007).
    PrivateEmail {
        /// The remote's explanation, with the link to the email settings.
        message: String,
    },
    /// A hook refused the push: the local `pre-push` hook or a server-side hook.
    Hook {
        /// Where the hook ran.
        side: HookSide,
        /// What the hook printed.
        output: String,
    },
    /// Any other refusal, with git's output for the details view.
    Other {
        /// The rejection lines and the remote's messages.
        output: String,
    },
}

/// Where a refusing hook ran.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HookSide {
    /// The repository's own `pre-push` hook: "Push without hooks" can skip it.
    Local,
    /// A `pre-receive` or `update` hook on the server.
    Remote,
}

/// The `[rejected]` reasons that mean "the remote moved ahead of what you have".
const BEHIND_REMOTE: &[&str] = &["non-fast-forward", "fetch first", "stale info"];

/// Classifies a push git refused. `rejections` are the reasons in parentheses of the porcelain
/// `!` lines, each with its status (`rejected` or `remote rejected`); `remote` the remote's
/// messages; `stderr` the whole of stderr. Returns `None` when nothing was refused (a failure
/// to connect or authenticate is not a rejection).
pub(super) fn classify(
    rejections: &[(String, String)],
    remote: &[String],
    stderr: &str,
) -> Option<RejectReason> {
    let message = remote.join("\n");
    let mentions = |needle: &str| message.contains(needle);
    if rejections.is_empty() {
        return local_hook(stderr);
    }
    let reasons = || rejections.iter().map(|(_, reason)| reason.as_str());
    if rejections
        .iter()
        .any(|(status, reason)| status == "rejected" && BEHIND_REMOTE.contains(&reason.as_str()))
    {
        return Some(RejectReason::NonFastForward);
    }
    if reasons().any(|reason| reason.contains("without `workflow` scope")) {
        return Some(RejectReason::WorkflowScope);
    }
    if mentions("GH007") || reasons().any(|reason| reason.contains("email privacy restrictions")) {
        return Some(RejectReason::PrivateEmail { message });
    }
    if mentions("PUSH PROTECTION") || mentions("Push cannot contain secrets") {
        return Some(RejectReason::PushProtection { message });
    }
    if mentions("GH006")
        || mentions("GH013")
        || reasons().any(|reason| {
            reason == "protected branch hook declined"
                || reason.contains("repository rule violations")
        })
    {
        return Some(RejectReason::Protected { message });
    }
    if reasons().any(|reason| reason.ends_with("hook declined")) {
        return Some(RejectReason::Hook {
            side: HookSide::Remote,
            output: message,
        });
    }
    let mut output: Vec<String> = rejections
        .iter()
        .map(|(status, reason)| format!("[{status}] ({reason})"))
        .collect();
    output.extend(remote.iter().cloned());
    Some(RejectReason::Other {
        output: output.join("\n"),
    })
}

/// One place where push protection found a secret, read from the remote's report
/// ([`detected_secrets`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetectedSecret {
    /// The kind of secret, as GitHub names it (`GitHub Personal Access Token`).
    pub kind: String,
    /// The file it is in, relative to the repository root.
    pub path: String,
    /// The line in that file, when the report gives one.
    pub line: Option<u32>,
    /// The commit that adds it, as printed (a full or abbreviated id).
    pub commit: String,
    /// The page that allows this secret (`…/security/secret-scanning/unblock-secret/<id>`),
    /// when the report has one: organisations can turn bypassing off.
    pub bypass_url: Option<String>,
    /// The last segment of `bypass_url`: what the bypass API calls the placeholder id.
    pub placeholder_id: Option<String>,
}

/// The em dash GitHub rules its push-protection report with.
const RULE: char = '\u{2014}';

/// The path segment before the placeholder id in an unblock link.
const UNBLOCK_SEGMENT: &str = "/security/secret-scanning/unblock-secret/";

/// The secrets a push-protection report names, in its order: one entry per location, so a
/// secret found in two commits is listed twice with the same link.
///
/// `message` is the remote's text as [`RejectReason::PushProtection`] carries it. The report
/// has one block per secret: a header `—— <kind> ——…`, `locations:` with `- commit: <id>`
/// and `path: <file>:<line>` pairs, and (when bypassing is allowed) the unblock link. Lines that
/// fit none of these are skipped, so a report in a newer layout yields fewer entries, never
/// wrong ones; an empty result leaves the raw text to show.
pub fn detected_secrets(message: &str) -> Vec<DetectedSecret> {
    let mut secrets: Vec<DetectedSecret> = Vec::new();
    let mut kind: Option<&str> = None;
    // Where the current block's entries start, so its link reaches all of them.
    let mut block_start = 0;
    let mut commit: Option<&str> = None;
    for line in message.lines().map(str::trim) {
        if let Some(header) = secret_header(line) {
            kind = Some(header);
            block_start = secrets.len();
            commit = None;
        } else if let Some(id) = line.strip_prefix("- commit:") {
            // An empty field names nothing: the location is skipped.
            commit = Some(id.trim()).filter(|id| !id.is_empty());
        } else if let Some(place) = line.strip_prefix("path:") {
            let (Some(kind), Some(commit)) = (kind, commit.take()) else {
                continue;
            };
            let place = place.trim();
            if place.is_empty() {
                continue;
            }
            let (path, line_number) = match place.rsplit_once(':') {
                Some((path, number)) if !path.is_empty() => match number.parse() {
                    Ok(number) => (path, Some(number)),
                    Err(_) => (place, None),
                },
                _ => (place, None),
            };
            secrets.push(DetectedSecret {
                kind: kind.to_owned(),
                path: path.to_owned(),
                line: line_number,
                commit: commit.to_owned(),
                bypass_url: None,
                placeholder_id: None,
            });
        } else if let Some((url, id)) = unblock_link(line) {
            for secret in secrets.iter_mut().skip(block_start) {
                secret.bypass_url = Some(url.to_owned());
                secret.placeholder_id = Some(id.to_owned());
            }
        }
    }
    secrets
}

/// The secret type of a block header (`—— GitHub Personal Access Token ————`); `None`
/// for any other line, the report's all-dash rule included.
fn secret_header(line: &str) -> Option<&str> {
    let rest = line.strip_prefix(RULE)?;
    let kind = rest.trim_matches(RULE).trim();
    (!kind.is_empty() && line.ends_with(RULE)).then_some(kind)
}

/// The unblock link in `line` and its placeholder id.
fn unblock_link(line: &str) -> Option<(&str, &str)> {
    // Every URL on the line is looked at: a docs link may come first.
    line.match_indices("https://").find_map(|(start, _)| {
        let url = line
            .get(start..)?
            .split(char::is_whitespace)
            .next()?
            .trim_end_matches(['.', ',', ';', ')']);
        let (_, id) = url.split_once(UNBLOCK_SEGMENT)?;
        let id = id.split(['/', '?', '#']).next()?;
        (!id.is_empty()).then_some((url, id))
    })
}

/// What git prints when a refspec names nothing it can push: the local branch or tag is gone
/// (or has no commit yet), or the name fits several remote refs. git stops there, before any
/// hook runs.
const UNMATCHED_REFSPEC: &[&str] = &["error: src refspec ", "error: dst refspec "];

/// A failed local `pre-push` hook: git says it failed to push without any `fatal:` error
/// (which would mean it never got as far as the remote, or could not authenticate) and
/// without a refspec it could not match (which stops the push before the hook).
fn local_hook(stderr: &str) -> Option<RejectReason> {
    const FAILED: &str = "error: failed to push some refs";
    let failed_to_push = stderr.lines().any(|line| line.starts_with(FAILED));
    let fatal = stderr.lines().any(|line| line.starts_with("fatal:"));
    let unmatched = stderr.lines().any(|line| {
        UNMATCHED_REFSPEC
            .iter()
            .any(|prefix| line.starts_with(prefix))
    });
    if !failed_to_push || fatal || unmatched {
        return None;
    }
    let output: Vec<&str> = stderr
        .lines()
        .filter(|line| !line.starts_with(FAILED))
        .filter(|line| crate::parse_progress(line).is_none())
        .collect();
    Some(RejectReason::Hook {
        side: HookSide::Local,
        output: output.join("\n").trim().to_owned(),
    })
}

/// Whether `error` is a push (or fetch) the server refused because the account may not write
/// to the repository: GitHub's `Permission to owner/repo.git denied to user` (HTTPS and SSH
/// both print it), or HTTP status 403 from the smart protocol.
pub fn permission_denied(error: &crate::GitError) -> bool {
    let crate::GitError::Failed { stderr, .. } = error else {
        return false;
    };
    (stderr.contains("Permission to ") && stderr.contains(" denied to "))
        || stderr.contains("The requested URL returned error: 403")
}

/// The remotes a failed fetch could not find any more: the repository behind them was
/// deleted, renamed away or made private (GitHub answers "Repository not found" for all
/// three), or a local path no longer holds one. Empty when `error` is some other failure.
///
/// `git fetch --all` names each remote it could not fetch (`error: could not fetch
/// origin`); a fetch of one remote names none, so the list then holds an empty name.
pub fn remotes_gone(error: &crate::GitError) -> Vec<String> {
    let crate::GitError::Failed { stderr, .. } = error else {
        return Vec::new();
    };
    let gone = stderr.contains("Repository not found")
        || stderr.contains("does not appear to be a git repository")
        || (stderr.contains("fatal: repository '") && stderr.contains("' not found"));
    if !gone {
        return Vec::new();
    }
    let named: Vec<String> = stderr
        .lines()
        .filter_map(|line| line.trim().strip_prefix("error: could not fetch "))
        .map(str::to_owned)
        .collect();
    if named.is_empty() {
        vec![String::new()]
    } else {
        named
    }
}

/// What git, curl and ssh print just before the name of a server they could not reach: a name
/// that did not resolve, or an address where nothing answered.
const UNREACHABLE: [&str; 4] = [
    "Could not resolve host: ",
    "Could not resolve hostname ",
    "Failed to connect to ",
    "ssh: connect to host ",
];

/// The server a failed fetch, pull, push or clone could not reach at all: its name did not
/// resolve or nothing answered at its address, which is what having no network looks like.
/// `None` for every other failure; a server that answered and refused was reached.
///
/// The name is the server's as git printed it, without the port (curl writes
/// `github.com port 443` or `github.com:443`, depending on its version).
pub fn unreachable_host(error: &crate::GitError) -> Option<String> {
    let crate::GitError::Failed { stderr, .. } = error else {
        return None;
    };
    let named = stderr.lines().find_map(|line| {
        UNREACHABLE
            .iter()
            .find_map(|before| Some(line.split_once(before)?.1))
    })?;
    let host = named.split_whitespace().next()?.trim_end_matches(':');
    let host = match host.rsplit_once(':') {
        Some((name, port))
            if !name.contains(':')
                && !port.is_empty()
                && port.bytes().all(|b| b.is_ascii_digit()) =>
        {
            name
        }
        _ => host,
    };
    (!host.is_empty()).then(|| host.to_owned())
}

#[cfg(test)]
mod permission_tests {
    use super::{permission_denied, remotes_gone};
    use crate::GitError;

    #[test]
    fn a_remote_that_is_gone_is_told_from_other_fetch_failures() {
        // GitHub's answer for a deleted, renamed-away or now-private repository.
        assert_eq!(
            remotes_gone(&failed(
                "remote: Repository not found.\n\
                 fatal: repository 'https://github.com/octofork/Hello-World.git/' not found\n\
                 error: could not fetch origin"
            )),
            ["origin"]
        );
        assert_eq!(
            remotes_gone(&failed(
                "fatal: '/srv/git/gone.git' does not appear to be a git repository\n\
                 fatal: Could not read from remote repository."
            )),
            [""]
        );
        assert_eq!(
            remotes_gone(&failed(
                "fatal: unable to access 'https://github.com/o/r.git/': Could not resolve host: \
                 github.com\nerror: could not fetch origin"
            )),
            Vec::<String>::new()
        );
    }

    fn failed(stderr: &str) -> GitError {
        GitError::Failed {
            command: "git push".to_owned(),
            status: crate::ExitCode::Code(128),
            stderr: stderr.to_owned(),
        }
    }

    #[test]
    fn a_denied_push_is_told_from_other_failures() {
        // What git prints for a repository the account can read but not write to.
        assert!(permission_denied(&failed(
            "remote: Permission to octocat/Hello-World.git denied to octofork.\n\
             fatal: unable to access 'https://github.com/octocat/Hello-World.git/': The \
             requested URL returned error: 403"
        )));
        assert!(permission_denied(&failed(
            "ERROR: Permission to octocat/Hello-World.git denied to octofork.\n\
             fatal: Could not read from remote repository."
        )));
        assert!(!permission_denied(&failed(
            "fatal: unable to access 'https://github.com/octocat/Hello-World.git/': Could not \
             resolve host: github.com"
        )));
        assert!(!permission_denied(&GitError::NotFound {
            what: "main".to_owned()
        }));
    }
}
