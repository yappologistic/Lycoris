//! Accounts: who is signed in where, where each token comes from, and how a sign-in is kept
//! in the secret store.
//!
//! An account is a GitHub host and a login ([`AccountKey`]). Its token comes from one of
//! three places ([`TokenSource`]): the Secret Service (a pasted token or one from the device
//! flow), the GitHub CLI (`gh auth token`, asked again whenever it is needed and never
//! copied), or memory for this session only when no Secret Service is available.
//!
//! The secret store keeps one item per account. Its value is a small JSON document
//! ([`Credential`]): the token with its refresh data, or for a GitHub CLI account only a
//! marker that says "ask `gh`", so that accounts are discovered at start from
//! `SecretStore::accounts` whatever their source. A plain token string (no JSON) reads as a
//! token, so items written by hand or by an older build still work.

use std::fmt;

use chrono::{DateTime, TimeDelta, Utc};
use lycoris_git::{Interrupt, ToolCommand};
use lycoris_github::{Secret, Viewer};
use lycoris_store::{AccountKey, StoredToken};
use serde::{Deserialize, Serialize};

/// A signed-in (or signed-out) account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    /// Host and login.
    pub key: AccountKey,
    /// Where its token comes from.
    pub token_source: TokenSource,
    /// Whether its token works.
    pub status: AccountStatus,
    /// The profile GitHub reported for the token, once it has been checked this session.
    pub viewer: Option<Viewer>,
}

/// Where an account's token comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TokenSource {
    /// Stored in the Secret Service (a pasted token, or a device-flow token with its refresh
    /// token).
    Keyring,
    /// Asked of the GitHub CLI (`gh auth token`) when needed; `gh` owns its storage and
    /// refresh. Shown as "via GitHub CLI".
    GhCli,
    /// Held in memory until the app quits, because no Secret Service is available.
    Session,
}

/// Whether an account's token works.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AccountStatus {
    /// Requests go out with its token.
    Active,
    /// GitHub rejected the token (revoked, expired, or `gh` logged out). Cached data stays
    /// readable; nothing polls until the user signs in again.
    SignedOut,
}

/// What the secret store holds for an account.
#[derive(Clone)]
pub(crate) enum Credential {
    /// A token Lycoris keeps.
    Token {
        /// The access token.
        token: Secret,
        /// How to renew it, for an expiring device-flow token.
        refresh: Option<Refresh>,
    },
    /// Ask the GitHub CLI for the token.
    GhCli,
}

/// The renewal data of an expiring device-flow token.
#[derive(Clone)]
pub(crate) struct Refresh {
    /// The OAuth App the token came from; refreshing needs it.
    pub(crate) client_id: String,
    /// The single-use refresh token.
    pub(crate) token: Secret,
    /// When the access token stops working.
    pub(crate) expires_at: DateTime<Utc>,
}

impl fmt::Debug for Credential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Credential::Token { refresh, .. } => f
                .debug_struct("Token")
                .field("token", &"***")
                .field(
                    "expires_at",
                    &refresh.as_ref().map(|refresh| refresh.expires_at),
                )
                .finish(),
            Credential::GhCli => f.write_str("GhCli"),
        }
    }
}

/// The JSON shape of a stored credential. Not `Debug`: it holds the token in clear.
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
enum Stored {
    Token {
        token: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refresh_token: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expires_at: Option<DateTime<Utc>>,
    },
    GhCli,
}

impl Credential {
    /// The value written to the secret store.
    pub(crate) fn encode(&self) -> StoredToken {
        let stored = match self {
            Credential::Token { token, refresh } => Stored::Token {
                token: token.expose().to_owned(),
                client_id: refresh.as_ref().map(|refresh| refresh.client_id.clone()),
                refresh_token: refresh
                    .as_ref()
                    .map(|refresh| refresh.token.expose().to_owned()),
                expires_at: refresh.as_ref().map(|refresh| refresh.expires_at),
            },
            Credential::GhCli => Stored::GhCli,
        };
        // Serializing this enum of strings cannot fail; the empty fallback would only make
        // the account ask for a sign-in again.
        StoredToken::new(serde_json::to_string(&stored).unwrap_or_default())
    }

    /// Reads a stored value: Lycoris's JSON, or a bare token.
    pub(crate) fn decode(stored: &StoredToken) -> Option<Credential> {
        let text = stored.expose().trim();
        if text.is_empty() {
            return None;
        }
        if !text.starts_with('{') {
            return Some(Credential::Token {
                token: Secret::new(text.to_owned()),
                refresh: None,
            });
        }
        match serde_json::from_str::<Stored>(text).ok()? {
            Stored::GhCli => Some(Credential::GhCli),
            Stored::Token {
                token,
                client_id,
                refresh_token,
                expires_at,
            } => {
                let refresh = match (client_id, refresh_token, expires_at) {
                    (Some(client_id), Some(refresh_token), Some(expires_at)) => Some(Refresh {
                        client_id,
                        token: Secret::new(refresh_token),
                        expires_at,
                    }),
                    _ => None,
                };
                Some(Credential::Token {
                    token: Secret::new(token),
                    refresh,
                })
            }
        }
    }

    /// Whether the token should be renewed before use: it expires within five minutes.
    pub(crate) fn needs_refresh(&self, now: DateTime<Utc>) -> bool {
        match self {
            Credential::Token {
                refresh: Some(refresh),
                ..
            } => refresh.expires_at - now < TimeDelta::minutes(5),
            _ => false,
        }
    }
}

/// Asks the GitHub CLI for its token. A trait so tests never run the real `gh`.
pub trait GhCli: Send + Sync + fmt::Debug {
    /// The token `gh` holds for `host`, or `None` when `gh` is not installed or not logged
    /// in there. Blocks while `gh` runs: call it from a background task.
    fn token(&self, host: &str) -> Option<Secret>;
}

/// The real GitHub CLI: runs `gh auth token --hostname <host>`.
#[derive(Debug, Default, Clone, Copy)]
pub struct GhCliCommand;

impl GhCli for GhCliCommand {
    fn token(&self, host: &str) -> Option<Secret> {
        let output = ToolCommand::new("gh")
            .args(["auth", "token"])
            // One argument, so a host can never be read as an option.
            .arg(format!("--hostname={host}"))
            .run(&Interrupt::new());
        match output {
            Ok(output) if output.success() => {
                lycoris_github::auth::token_from_gh(&String::from_utf8_lossy(&output.stdout))
            }
            Ok(output) => {
                tracing::info!(host, code = output.code(), "gh has no token for this host");
                None
            }
            Err(error) => {
                tracing::info!(host, %error, "could not run gh");
                None
            }
        }
    }
}
