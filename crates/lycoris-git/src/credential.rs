//! Lycoris as git's credential helper and askpass program, over a per-operation Unix socket.
//!
//! Tokens never reach git through argv, the environment or a file. Instead, for each
//! network operation the app binds a [`Listener`] and runs git with the environment from
//! [`Listener::git_env`]. When git needs a credential it runs `lycoris git-credential get`
//! (injected as `credential.<url>.helper` for hosts with a Lycoris account, through
//! `GIT_CONFIG_COUNT`); when git or ssh needs an answer from the user it runs `lycoris
//! "<prompt>"` (`GIT_ASKPASS`, `SSH_ASKPASS` with `SSH_ASKPASS_REQUIRE=force`). Those helper
//! processes call [`run_credential_helper`] or [`run_askpass`], which connect to the socket
//! named by `LYCORIS_IPC`, prove they were started by this operation with the nonce from
//! `LYCORIS_IPC_NONCE`, send one [`Request`] and print the [`Reply`] for git.
//!
//! ```text
//! app ── Listener::bind ── $XDG_RUNTIME_DIR/lycoris/op-<pid>-<n>.sock (directory 0700)
//!  └─ git fetch (env: LYCORIS_IPC, LYCORIS_IPC_NONCE, askpass vars, helper config)
//!      └─ lycoris git-credential get ── socket ──▶ answer(Request) ──▶ Reply
//!      ──▶ stdout ──▶ git
//! ```
//!
//! # Wire format
//!
//! One request per connection. The helper writes `LYCORIS-IPC 1`, `nonce <hex>` and a kind
//! line (`credential get|store|erase` or `askpass`), each ending in `\n`, then the payload (the
//! credential's `key=value` lines, or the raw prompt), and shuts down its write half. The app
//! answers `ok\n` followed by the reply's payload, or `cancel\n`, and closes the connection. A
//! request with the wrong nonce gets no answer at all.
//!
//! # Invariants
//!
//! - The socket lives in a 0700 directory owned by the user and is removed when the
//!   [`Listener`] is dropped; the nonce is 128 random bits from the kernel.
//! - Passwords travel only as [`SecretString`], whose `Debug` and `Display` print `***`. The
//!   password git sends with `store` and `erase` is never forwarded to the app, and nothing
//!   but `username`, `password` and `password_expiry_utc` is ever returned to git (no
//!   `oauth_refresh_token`).
//!
//! # Threading
//!
//! The listener accepts on its own thread and answers each connection on a thread of its own,
//! so the answer callback may block (waiting for the user, or for a token from the keyring)
//! without holding up other requests.

mod client;
mod listener;
mod wire;

use std::fmt;

pub use crate::askpass::Prompt;
pub use client::{HelperError, IpcEndpoint, run_askpass, run_credential_helper};
pub use listener::{Answer, Listener};

/// What a helper process asks the app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// git's credential protocol (`lycoris git-credential <action>`).
    Credential {
        /// What git asks for.
        action: CredentialAction,
        /// `https`, `http`, ... as git sends it.
        protocol: String,
        /// The host, with a port when the URL has one (`github.com`, `127.0.0.1:8080`).
        host: String,
        /// The repository path, only when `credential.useHttpPath` is set.
        path: Option<String>,
        /// The user name from the URL, if it had one.
        username: Option<String>,
    },
    /// A prompt git or ssh would otherwise show on a terminal.
    Askpass(Prompt),
}

/// The operation git runs a credential helper for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CredentialAction {
    /// git needs a credential; answer with [`Reply::Credential`].
    Get,
    /// The credential worked. The reply is ignored.
    Store,
    /// The credential was rejected (the token is invalid or lacks access). The reply is ignored.
    Erase,
}

impl CredentialAction {
    /// git's name for the operation.
    pub fn as_str(self) -> &'static str {
        match self {
            CredentialAction::Get => "get",
            CredentialAction::Store => "store",
            CredentialAction::Erase => "erase",
        }
    }

    /// Parses git's name for the operation.
    pub fn parse(name: &str) -> Option<CredentialAction> {
        match name {
            "get" => Some(CredentialAction::Get),
            "store" => Some(CredentialAction::Store),
            "erase" => Some(CredentialAction::Erase),
            _ => None,
        }
    }
}

/// The app's answer to a [`Request`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    /// A credential for git (`get`).
    Credential {
        /// The user name (`x-access-token` for GitHub tokens).
        username: String,
        /// The password or token.
        password: SecretString,
        /// When the password stops working, in seconds since the Unix epoch; git then stops
        /// using it (`password_expiry_utc`).
        expires_at: Option<i64>,
    },
    /// The answer to an askpass prompt: a passphrase, a password, a user name, or `yes` to
    /// accept a host key.
    Text(SecretString),
    /// No answer: the user cancelled, or Lycoris has no credential for the host. git stops
    /// asking (`quit=1`) and the operation fails with an authentication error.
    Cancel,
}

impl Reply {
    /// A credential reply without an expiry.
    pub fn credential(username: impl Into<String>, password: SecretString) -> Reply {
        Reply::Credential {
            username: username.into(),
            password,
            expires_at: None,
        }
    }
}

/// A string that must never be printed: a password, a token or a passphrase. `Debug` and
/// `Display` print `***`; [`expose`](Self::expose) is the one way to read it.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretString(String);

impl SecretString {
    /// Wraps a secret.
    pub fn new(secret: impl Into<String>) -> SecretString {
        SecretString(secret.into())
    }

    /// The secret itself, for writing it to git.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***")
    }
}

impl fmt::Display for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_never_print() {
        let reply = Reply::credential("x-access-token", SecretString::new("ghp_secret"));
        let printed = format!("{reply:?}");
        assert!(!printed.contains("ghp_secret"), "{printed}");
        assert!(printed.contains("***"));
        assert_eq!(SecretString::new("hunter2").to_string(), "***");
    }

    #[test]
    fn actions_round_trip_through_their_names() {
        for action in [
            CredentialAction::Get,
            CredentialAction::Store,
            CredentialAction::Erase,
        ] {
            assert_eq!(CredentialAction::parse(action.as_str()), Some(action));
        }
        assert_eq!(CredentialAction::parse("capability"), None);
    }
}
