//! What GitHub knows about an account's identity: its email addresses and its public signing
//! keys. The commit box uses them to say, before a commit is
//! made, when GitHub will not link it to the account or will show it as Unverified.
//!
//! - `GET /user/emails`: the signed-in account's addresses, with `verified` and `primary`.
//!   Tokens need the `user:email` scope, which `gh` tokens and the classic scopes this app
//!   asks for lack: such a token is answered 403 or 404, and the caller hides the check for
//!   the account (the capability rule).
//! - `GET /users/{login}/gpg_keys` and `GET /users/{login}/ssh_signing_keys`: an account's
//!   public signing keys, readable by anyone, no scope needed.
//!
//! Each list is read as one page of 100: an account with more addresses or keys than that is
//! not one these checks are for, and a key missing from the page only costs a note.
//!
//! Source: "List email addresses for the authenticated user", "List GPG keys for a user" and
//! "List SSH signing keys for a user" in GitHub's REST reference for API version 2026-03-10
//! (<https://docs.github.com/rest/users/emails>, <https://docs.github.com/rest/users/gpg-keys>,
//! <https://docs.github.com/rest/users/ssh-signing-keys>, read 2026-12-12). Email fields:
//! `email`, `primary`, `verified`, `visibility`. GPG key fields: `key_id`, `subkeys` (each
//! with its own `key_id`), `emails`, `can_sign`, `revoked`. SSH signing key fields: `key`,
//! `id`, `title`, `created_at`.

use serde::Deserialize;

use crate::Client;
use crate::error::ApiError;

const EMAILS_ROUTE: &str = "GET /user/emails";
const GPG_KEYS_ROUTE: &str = "GET /users/{username}/gpg_keys";
const SSH_SIGNING_KEYS_ROUTE: &str = "GET /users/{username}/ssh_signing_keys";

/// One of the signed-in account's email addresses.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AccountEmail {
    /// The address, as the account holder typed it.
    pub email: String,
    /// The account holder proved they own it; GitHub links commits only to verified ones.
    pub verified: bool,
    /// The account's primary address.
    pub primary: bool,
}

/// One of an account's GPG keys, as far as signing checks need it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpgKey {
    /// The 16-hex-digit long key id of the primary key (upper case, as GitHub sends it).
    pub key_id: String,
    /// The long key ids of its subkeys.
    pub subkey_ids: Vec<String>,
    /// The key can make signatures.
    pub can_sign: bool,
    /// The key was revoked: GitHub no longer verifies signatures made with it.
    pub revoked: bool,
}

impl GpgKey {
    /// Whether `signing_key` (git's `user.signingKey`: a long id, a fingerprint, either with
    /// `0x` and a trailing `!`) names this key or one of its subkeys. A fingerprint ends with
    /// the long id, so its last 16 digits are compared. An email address or a short id
    /// matches nothing: it cannot be told apart without asking gpg.
    pub fn matches(&self, signing_key: &str) -> bool {
        let Some(id) = long_key_id(signing_key) else {
            return false;
        };
        std::iter::once(&self.key_id)
            .chain(&self.subkey_ids)
            .any(|known| known.eq_ignore_ascii_case(&id))
    }

    /// Whether `signing_key` is written in a form [`GpgKey::matches`] can compare: a long id
    /// or a fingerprint. For anything else (an email address, a short id, a name) "matches
    /// no key" says nothing about the account, only that gpg would have to be asked.
    pub fn can_compare(signing_key: &str) -> bool {
        long_key_id(signing_key).is_some()
    }
}

/// The long key id `signing_key` ends with, if it is a long id or a fingerprint.
fn long_key_id(signing_key: &str) -> Option<String> {
    let trimmed = signing_key.trim().trim_end_matches('!');
    let hex = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    let hex: String = hex.chars().filter(|c| !c.is_whitespace()).collect();
    let usable = hex.len() >= 16 && hex.chars().all(|c| c.is_ascii_hexdigit());
    usable.then(|| hex[hex.len() - 16..].to_ascii_uppercase())
}

/// One of an account's SSH signing keys.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SshSigningKey {
    /// The public key, `<type> <base64>` (GitHub drops the comment).
    pub key: String,
    /// The name the account holder gave it.
    pub title: String,
}

impl SshSigningKey {
    /// Whether `public_key` (an OpenSSH public key line, with or without a comment) is this
    /// key: same type and same key material.
    pub fn matches(&self, public_key: &str) -> bool {
        let mut ours = self.key.split_whitespace();
        let mut theirs = public_key.split_whitespace();
        matches!(
            (ours.next(), ours.next(), theirs.next(), theirs.next()),
            (Some(a_type), Some(a_key), Some(b_type), Some(b_key))
                if a_type == b_type && a_key == b_key
        )
    }
}

#[derive(Deserialize)]
struct WireGpgKey {
    key_id: String,
    #[serde(default)]
    subkeys: Vec<WireSubkey>,
    #[serde(default)]
    can_sign: bool,
    #[serde(default)]
    revoked: bool,
}

#[derive(Deserialize)]
struct WireSubkey {
    key_id: Option<String>,
}

impl From<WireGpgKey> for GpgKey {
    fn from(wire: WireGpgKey) -> GpgKey {
        GpgKey {
            key_id: wire.key_id,
            subkey_ids: wire
                .subkeys
                .into_iter()
                .filter_map(|subkey| subkey.key_id)
                .collect(),
            can_sign: wire.can_sign,
            revoked: wire.revoked,
        }
    }
}

impl Client {
    /// The signed-in account's email addresses (module docs). A token without the
    /// `user:email` scope is answered 403 or 404 ([`ApiError::NotFound`]).
    #[tracing::instrument(skip_all)]
    pub async fn account_emails(&self) -> Result<Vec<AccountEmail>, ApiError> {
        let mut url = self.rest_url(&["user", "emails"]);
        url.query_pairs_mut().append_pair("per_page", "100");
        let (emails, _) = self.get_json(url, EMAILS_ROUTE).await?;
        Ok(emails)
    }

    /// `login`'s public GPG keys (module docs).
    #[tracing::instrument(skip_all)]
    pub async fn gpg_keys(&self, login: &str) -> Result<Vec<GpgKey>, ApiError> {
        let mut url = self.rest_url(&["users", login, "gpg_keys"]);
        url.query_pairs_mut().append_pair("per_page", "100");
        let (keys, _): (Vec<WireGpgKey>, _) = self.get_json(url, GPG_KEYS_ROUTE).await?;
        Ok(keys.into_iter().map(GpgKey::from).collect())
    }

    /// `login`'s public SSH signing keys (module docs).
    #[tracing::instrument(skip_all)]
    pub async fn ssh_signing_keys(&self, login: &str) -> Result<Vec<SshSigningKey>, ApiError> {
        let mut url = self.rest_url(&["users", login, "ssh_signing_keys"]);
        url.query_pairs_mut().append_pair("per_page", "100");
        let (keys, _) = self.get_json(url, SSH_SIGNING_KEYS_ROUTE).await?;
        Ok(keys)
    }
}

/// Whether `email` is one of GitHub's noreply addresses on `host` (`<id>+<login>@users.noreply.github.com`,
/// or the older `<login>@users.noreply.github.com`): GitHub always links those to the account.
pub fn is_noreply(email: &str, host: &str) -> bool {
    email
        .rsplit_once('@')
        .is_some_and(|(_, domain)| domain.eq_ignore_ascii_case(&format!("users.noreply.{host}")))
}

#[cfg(test)]
mod tests {
    use super::{GpgKey, SshSigningKey, is_noreply};

    fn key() -> GpgKey {
        GpgKey {
            key_id: "3262EFF25BA0D270".to_owned(),
            subkey_ids: vec!["4A595D4C72EE49C7".to_owned()],
            can_sign: true,
            revoked: false,
        }
    }

    #[test]
    fn a_gpg_key_matches_its_long_id_fingerprint_and_subkeys() {
        assert!(key().matches("3262EFF25BA0D270"));
        assert!(key().matches("0x3262eff25ba0d270!"));
        assert!(key().matches("4A595D4C72EE49C7"));
        assert!(key().matches("ABCD 1234 0000 1111 2222 3333 3262 EFF2 5BA0 D270"));
        assert!(!key().matches("5BA0D270"), "short ids are not compared");
        assert!(!key().matches("ada@example.com"));
        assert!(!key().matches("1111111111111111"));
    }

    #[test]
    fn an_ssh_key_matches_type_and_material_not_the_comment() {
        let known = SshSigningKey {
            key: "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOrX".to_owned(),
            title: "laptop".to_owned(),
        };
        assert!(known.matches("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOrX ada@laptop\n"));
        assert!(!known.matches("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOrY"));
        assert!(!known.matches("ssh-rsa AAAAC3NzaC1lZDI1NTE5AAAAIOrX"));
        assert!(!known.matches(""));
    }

    #[test]
    fn noreply_addresses_are_recognised_by_domain() {
        assert!(is_noreply("1+ada@users.noreply.github.com", "github.com"));
        assert!(is_noreply("ada@users.noreply.github.com", "github.com"));
        assert!(is_noreply("1+ada@USERS.NOREPLY.ghe.example", "ghe.example"));
        assert!(!is_noreply("ada@example.com", "github.com"));
        assert!(!is_noreply("1+ada@users.noreply.github.com", "ghe.example"));
    }
}
