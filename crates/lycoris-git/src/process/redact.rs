//! Redaction of command lines and stderr before they reach a log line or an error.
//!
//! Tokens never go into argv by design, but a user can paste a URL with credentials
//! (`https://user:token@host/repo`) into a clone dialog, and git can echo such a URL back on
//! stderr. Both pass through here.

use std::borrow::Cow;
use std::ffi::OsStr;

/// The placeholder that replaces a secret.
const HIDDEN: &str = "***";

/// Formats a program and its arguments for logs and errors, with secrets hidden.
///
/// An argument that is only an `extraheader` setting's name (`git config http.extraheader
/// "AUTHORIZATION: …"`) hides the whole argument after it: that one is the value.
pub(crate) fn command_line(program: &OsStr, args: &[impl AsRef<OsStr>]) -> String {
    let mut line = program.to_string_lossy().into_owned();
    let mut value_follows = false;
    for arg in args {
        let arg = arg.as_ref().to_string_lossy();
        line.push(' ');
        if value_follows {
            line.push_str(HIDDEN);
            value_follows = false;
            continue;
        }
        line.push_str(&redact(&arg));
        value_follows = names_extraheader(&arg);
    }
    line
}

/// Whether `arg` is an `extraheader` setting's name alone, with no value in it.
fn names_extraheader(arg: &str) -> bool {
    arg.to_ascii_lowercase().ends_with("extraheader")
}

/// Whether `ch` ends an `extraheader` setting's name: `=`, a space or a tab (git config
/// prints `name<TAB>value`).
fn ends_setting_name(ch: char) -> bool {
    ch == '=' || ch.is_whitespace()
}

/// Hides URL user info, name and password (`scheme://user:secret@` → `scheme://***@`)
/// and the value of any `extraheader` setting (which carries HTTP authorization).
pub(crate) fn redact(text: &str) -> Cow<'_, str> {
    if let Some(index) = text.to_ascii_lowercase().find("extraheader")
        && let Some(separator) = text
            .get(index..)
            .and_then(|rest| rest.find(ends_setting_name))
    {
        // What comes before the value still goes through the URL rule: the setting's own name
        // holds a URL (`http.<url>.extraheader`), which may carry user info.
        let keep = text.get(..index + separator + 1).unwrap_or_default();
        return Cow::Owned(format!("{}{HIDDEN}", redact_urls(keep)));
    }
    redact_urls(text)
}

/// Hides every URL's user info in `text`, except git's conventional `git@`.
fn redact_urls(text: &str) -> Cow<'_, str> {
    if !text.contains("://") {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(scheme_end) = rest.find("://") {
        let authority_start = scheme_end + 3;
        out.push_str(rest.get(..authority_start).unwrap_or_default());
        rest = rest.get(authority_start..).unwrap_or_default();
        let authority_len = authority_len(rest);
        let authority = rest.get(..authority_len).unwrap_or_default();
        match authority.rfind('@') {
            Some(at) => {
                let user_info = authority.get(..at).unwrap_or_default();
                // User info is hidden whole, name included: a token may be the password, the
                // whole user info (`https://ghp_x@github.com`), or the user name before a
                // placeholder password (`https://<token>:x-oauth-basic@github.com`, `<token>:@`).
                // Only git's conventional SSH user stays.
                if user_info.is_empty() || user_info == "git" {
                    out.push_str(user_info);
                } else {
                    out.push_str(HIDDEN);
                }
                out.push_str(authority.get(at..).unwrap_or_default());
            }
            None => out.push_str(authority),
        }
        rest = rest.get(authority_len..).unwrap_or_default();
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// How much of `rest` (the text after a `://`) is the URL's authority, user info included.
///
/// The URL runs to whitespace or to a `://` that starts another URL ([`url_len`]). A password
/// may hold unencoded `/`, `?`, `#`, `@` or `://` (`https://user:pa/ss@host`),
/// so user info ends at the URL's last `@` whenever what precedes it reads as `user:…` (no `/`
/// in the user name), and the authority runs on to the first `/` after that `@`. This leans
/// towards hiding: in `https://u:p@host/a@b` everything up to the second `@` counts as user
/// info, which hides the host too but never the password.
///
/// Otherwise an `@` before the first `/` ends a bare token (`https://ghp_x@host/o/r@v1`), and
/// an `@` after it is left in the path only when what precedes that `/` reads as a host name
/// ([`reads_as_host`]: `https://github.com/o/r/blob/v1@2/x`). Any other shape is ambiguous, a
/// token holding `/` (`https://tok/en@host/o/r`) or a path `@` after a host name without a dot,
/// and is hidden up to the last `@`. A quote does not end the authority: a
/// password may hold one, and a quote closing a quoted URL (`'https://a:b@h'`) stays with the
/// host, after the `@`.
fn authority_len(rest: &str) -> usize {
    let span = url_len(rest);
    let span_text = rest.get(..span).unwrap_or_default();
    let first_slash = span_text.find('/').unwrap_or(span);
    let Some(at) = span_text.rfind('@') else {
        return first_slash;
    };
    let names_a_user = span_text
        .get(..at)
        .and_then(|user_info| user_info.split_once(':'))
        .is_some_and(|(user, _)| !user.contains('/'));
    let before_slash = span_text.get(..first_slash).unwrap_or_default();
    if !names_a_user && (before_slash.contains('@') || reads_as_host(before_slash)) {
        return first_slash;
    }
    span_text
        .get(at..)
        .and_then(|host| host.find('/'))
        .map_or(span, |slash| at + slash)
}

/// How much of `rest` (the text after a `://`) is one URL: up to whitespace, or up to a `://`
/// that starts another URL in the same argument (`http.https://h.proxy=http://u:s@proxy`).
/// A `://` inside `user:password` (a `:` with no `/` before it) is part of
/// the password (`https://user:foo://bar@host`), as is every later one.
fn url_len(rest: &str) -> usize {
    let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
    let text = rest.get(..end).unwrap_or_default();
    let next_url = text.find("://");
    let in_password = |before: &str| {
        before
            .find(':')
            .is_some_and(|colon| !before.get(..colon).unwrap_or_default().contains('/'))
    };
    match next_url {
        Some(at) if !in_password(text.get(..at).unwrap_or_default()) => at,
        _ => end,
    }
}

/// Whether `text` (what precedes a URL's first `/`) reads as a host and nothing else: a name
/// with a dot or `localhost`, of letters, digits, `.` and `-`, with an optional `:port`. (An
/// IPv6 literal never gets here: its `:` reads as `user:` first, and hides.)
fn reads_as_host(text: &str) -> bool {
    let host = match text.rsplit_once(':') {
        Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => host,
        _ => text,
    };
    (host.contains('.') || host.eq_ignore_ascii_case("localhost"))
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
}

/// The last `lines` lines of `stderr`, redacted, for error messages and logs.
pub(crate) fn stderr_tail(stderr: &[u8], lines: usize) -> String {
    let text = String::from_utf8_lossy(stderr);
    let kept: Vec<&str> = text
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty())
        .collect();
    let start = kept.len().saturating_sub(lines);
    kept.get(start..)
        .unwrap_or_default()
        .iter()
        .map(|line| redact(line))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hides_url_passwords_and_bare_tokens() {
        let cases = [
            (
                "https://user:s3cret@github.com/o/r",
                "https://***@github.com/o/r",
            ),
            (
                "https://ghp_abc@github.com/o/r",
                "https://***@github.com/o/r",
            ),
            ("ssh://git@github.com/o/r", "ssh://git@github.com/o/r"),
            // A password with an unencoded `@`: user info ends at the last one.
            (
                "https://user:p@ss@github.com/o/r",
                "https://***@github.com/o/r",
            ),
            ("https://github.com/o/r", "https://github.com/o/r"),
            // GitHub's documented form puts the token first, as the user name.
            (
                "https://ghp_abc123:x-oauth-basic@github.com/o/r.git",
                "https://***@github.com/o/r.git",
            ),
            (
                "https://ghp_abc123:@github.com/o/r.git",
                "https://***@github.com/o/r.git",
            ),
            (
                "fatal: 'https://a:b@h/x' and https://c:d@h2",
                "fatal: 'https://***@h/x' and https://***@h2",
            ),
            ("plain argument", "plain argument"),
            (
                "http.https://h/.extraheader=AUTHORIZATION: bearer x",
                "http.https://h/.extraheader=***",
            ),
            // Both secrets on one line: the header's and the URL's.
            (
                "http.https://user:s3cret@h/.extraheader=AUTHORIZATION: bearer x",
                "http.https://***@h/.extraheader=***",
            ),
            // A second URL in one argument is redacted on its own.
            (
                "http.https://example.com.proxy=http://user:s3cret@proxy:8080",
                "http.https://example.com.proxy=http://***@proxy:8080",
            ),
            // A password with an unencoded `/`, `?` or `#`.
            (
                "https://user:pa/ss@github.com/o/r",
                "https://***@github.com/o/r",
            ),
            (
                "https://user:p/a?s#s@github.com/o/r and more",
                "https://***@github.com/o/r and more",
            ),
            (
                "https://user:ab@c/d@github.com/o/r",
                "https://***@github.com/o/r",
            ),
            // An `@` in the path of a URL without user info is not user info.
            (
                "https://github.com/o/r/blob/v1@2/x",
                "https://github.com/o/r/blob/v1@2/x",
            ),
            (
                "https://ghp_abc@github.com/o/r@v1",
                "https://***@github.com/o/r@v1",
            ),
            // A password holding `://`, and bare tokens holding `/`.
            ("https://user:foo://bar@host/o/r", "https://***@host/o/r"),
            ("https://tok/en@host/o/r", "https://***@host/o/r"),
            ("https://ab/cd/ef@host/o/r and", "https://***@host/o/r and"),
            ("https://ab/cd:ef@host/o/r", "https://***@host/o/r"),
            // An `@` in a path after a host name stays; after a bare name it is ambiguous.
            ("https://localhost/a@b", "https://localhost/a@b"),
            // `host:port/a@b` reads as `user:pa/ss@b` too: hidden.
            ("https://localhost:8080/a@b", "https://***@b"),
            ("https://intranet/a@b", "https://***@b"),
        ];
        for (input, expected) in cases {
            assert_eq!(redact(input), expected, "{input}");
        }
    }

    #[test]
    fn command_lines_are_redacted_per_argument() {
        let line = command_line(
            OsStr::new("git"),
            &["clone", "https://u:p@h/r", "--", "dir"],
        );
        assert_eq!(line, "git clone https://***@h/r -- dir");
    }

    /// The three shapes that leaked.
    #[test]
    fn an_extraheader_value_in_its_own_argument_or_after_a_tab_and_a_quoted_password_are_hidden() {
        let line = command_line(
            OsStr::new("git"),
            &[
                "config",
                "--get",
                "http.extraheader",
                "AUTHORIZATION: bearer ghp_SECRET",
            ],
        );
        assert_eq!(line, "git config --get http.extraheader ***");
        let line = command_line(
            OsStr::new("git"),
            &["config", "HTTP.https://h/.ExtraHeader", "bearer x", "next"],
        );
        assert_eq!(line, "git config HTTP.https://h/.ExtraHeader *** next");
        assert_eq!(
            redact("http.extraheader\tAUTHORIZATION: bearer ghp_SECRET"),
            "http.extraheader\t***"
        );
        for (input, expected) in [
            (
                "https://user:sec'ret@github.com/o/r",
                "https://***@github.com/o/r",
            ),
            (
                "https://user:sec\"ret@github.com/o/r",
                "https://***@github.com/o/r",
            ),
            // A quoted URL keeps its closing quote after the host.
            ("fatal: 'https://a:b@h' gone", "fatal: 'https://***@h' gone"),
            (
                "\"https://h\" and https://x:y@z",
                "\"https://h\" and https://***@z",
            ),
        ] {
            assert_eq!(redact(input), expected, "{input}");
        }
    }

    #[test]
    fn stderr_tail_keeps_the_last_non_empty_lines() {
        let tail = stderr_tail(b"one\n\ntwo\r\nthree https://u:p@h\n", 2);
        assert_eq!(tail, "two\nthree https://***@h");
    }
}
