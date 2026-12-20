//! Askpass prompts: what git or ssh asks when it runs Lycoris as `GIT_ASKPASS`/`SSH_ASKPASS`.
//!
//! The prompt arrives as free text, so [`Prompt::classify`] recognises the prompts git and
//! OpenSSH print (`LC_MESSAGES=C`, so they are always English) and pulls out what the UI shows:
//! the key file for a passphrase, the host and fingerprint for an unknown host key, the URL
//! for a user name or password. Anything else stays [`Prompt::Other`] with its text.

/// One askpass prompt, classified.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Prompt {
    /// ssh needs the passphrase of a private key (`Enter passphrase for key '<file>': `).
    Passphrase {
        /// The key file as ssh named it.
        key: String,
    },
    /// ssh meets a host it does not know and asks whether to trust its key. Answer `yes` only
    /// after the user confirmed the fingerprint.
    HostKey {
        /// The host as ssh printed it (`github.com (140.82.121.4)`).
        host: String,
        /// The key fingerprint (`SHA256:+DiY3wvv…`).
        fingerprint: String,
        /// ssh's whole message, for the details view.
        message: String,
    },
    /// git needs a user name for `url` (`Username for 'https://example.com': `).
    Username {
        /// The URL git is authenticating to.
        url: String,
    },
    /// git needs a password for `url`, or ssh a password for `user@host`.
    Password {
        /// The URL or `user@host`.
        url: String,
    },
    /// Any other prompt (a security key PIN, a confirmation); shown as text.
    Other {
        /// The prompt as printed.
        text: String,
    },
}

impl Prompt {
    /// Classifies a prompt by the wording git 2.41+ and OpenSSH 8+ use.
    pub fn classify(text: &str) -> Prompt {
        let trimmed = text.trim();
        if let Some(rest) = trimmed.strip_prefix("Enter passphrase for ") {
            let rest = rest.strip_prefix("key ").unwrap_or(rest);
            return Prompt::Passphrase {
                key: quoted(rest)
                    .unwrap_or(rest.trim_end_matches(':'))
                    .to_owned(),
            };
        }
        if trimmed.contains("Are you sure you want to continue connecting")
            && let Some(fingerprint) = host_key_fingerprint(trimmed)
        {
            let host = trimmed
                .split_once("authenticity of host ")
                .and_then(|(_, rest)| quoted(rest))
                .unwrap_or_default();
            return Prompt::HostKey {
                host: host.to_owned(),
                fingerprint: fingerprint.to_owned(),
                message: trimmed.to_owned(),
            };
        }
        if let Some(rest) = trimmed.strip_prefix("Username for ")
            && let Some(url) = quoted(rest)
        {
            return Prompt::Username {
                url: url.to_owned(),
            };
        }
        if let Some(rest) = trimmed.strip_prefix("Password for ")
            && let Some(url) = quoted(rest)
        {
            return Prompt::Password {
                url: url.to_owned(),
            };
        }
        // ssh password authentication: `user@host's password: `, or with keyboard-interactive
        // `(user@host) Password: `.
        if let Some(user_host) = trimmed.strip_suffix("'s password:") {
            return Prompt::Password {
                url: user_host.to_owned(),
            };
        }
        if let Some(rest) = trimmed.strip_prefix('(')
            && let Some((user_host, tail)) = rest.split_once(") ")
            && tail.eq_ignore_ascii_case("password:")
        {
            return Prompt::Password {
                url: user_host.to_owned(),
            };
        }
        Prompt::Other {
            text: text.to_owned(),
        }
    }
}

/// The text between the first pair of single quotes in `text`.
fn quoted(text: &str) -> Option<&str> {
    let (_, rest) = text.split_once('\'')?;
    let (inside, _) = rest.split_once('\'')?;
    Some(inside)
}

/// `SHA256:…` from ssh's `<TYPE> key fingerprint is SHA256:….` line.
fn host_key_fingerprint(text: &str) -> Option<&str> {
    let line = text
        .lines()
        .find(|line| line.contains("key fingerprint is "))?;
    let (_, fingerprint) = line.split_once("key fingerprint is ")?;
    let fingerprint = fingerprint.trim().trim_end_matches('.');
    (!fingerprint.is_empty()).then_some(fingerprint)
}
