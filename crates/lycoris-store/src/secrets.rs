//! Token storage behind one trait: the Secret Service in the app, memory in tests and when no
//! keyring is available.

use std::collections::BTreeMap;
use std::fmt;

use parking_lot::Mutex;

/// Identifies an account: a GitHub host and a login on it. Credentials, repository bindings
/// and sign-in notices are keyed by it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AccountKey {
    /// Host name, such as `github.com`.
    pub host: String,
    /// The user's login on that host.
    pub login: String,
}

impl AccountKey {
    /// Builds a key from a host and a login.
    pub fn new(host: impl Into<String>, login: impl Into<String>) -> AccountKey {
        AccountKey {
            host: host.into(),
            login: login.into(),
        }
    }
}

impl fmt::Display for AccountKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} on {}", self.login, self.host)
    }
}

/// A stored credential (a token, or a JSON document holding a token and its refresh data).
///
/// `Debug` and `Display` print `***`, so a token cannot reach a log by accident. Read the
/// value only where it is sent, with [`StoredToken::expose`].
#[derive(Clone, PartialEq, Eq)]
pub struct StoredToken(String);

impl StoredToken {
    /// Wraps a secret value.
    pub fn new(value: String) -> StoredToken {
        StoredToken(value)
    }

    /// The secret value.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for StoredToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***")
    }
}

impl fmt::Display for StoredToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***")
    }
}

/// Why a secret operation failed. Callers branch on it: `Unavailable` means "keep tokens
/// for this session only and say so", `Dismissed` means the user cancelled the unlock prompt.
#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    /// No Secret Service is running (nothing provides `org.freedesktop.secrets`).
    #[error("no secret service is available")]
    Unavailable(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// The user dismissed the keyring's unlock prompt.
    #[error("the keyring unlock was dismissed")]
    Dismissed,
    /// The stored secret is not valid UTF-8, so it was not written by Lycoris.
    #[error("the stored secret for {account} is not text")]
    NotText {
        /// Whose secret it is.
        account: AccountKey,
    },
    /// Any other failure of the keyring.
    #[error("the keyring failed")]
    Backend(#[source] Box<dyn std::error::Error + Send + Sync>),
}

/// A place to keep one secret per account.
///
/// Implementations block (the keyring talks D-Bus), so call them from background tasks.
/// Contract, checked for every implementation by the store's tests:
/// - `get` returns what the last `set` for that key stored, or `None`;
/// - `set` replaces any previous secret for the key and leaves other keys alone;
/// - `delete` reports whether something was removed and is a no-op the second time;
/// - `accounts` lists every key with a stored secret, sorted.
pub trait SecretStore: Send + Sync + fmt::Debug {
    /// The secret stored for `account`, if any.
    fn get(&self, account: &AccountKey) -> Result<Option<StoredToken>, SecretError>;
    /// Stores `token` for `account`, replacing any previous one.
    fn set(&self, account: &AccountKey, token: &StoredToken) -> Result<(), SecretError>;
    /// Removes the secret for `account`; returns whether one existed.
    fn delete(&self, account: &AccountKey) -> Result<bool, SecretError>;
    /// Every account with a stored secret, sorted by host then login.
    fn accounts(&self) -> Result<Vec<AccountKey>, SecretError>;
}

/// Secrets held in memory for the life of the process: for tests, and for session-only
/// sign-in when no Secret Service is available (never written anywhere).
#[derive(Debug, Default)]
pub struct MemoryStore {
    secrets: Mutex<BTreeMap<AccountKey, StoredToken>>,
}

impl MemoryStore {
    /// An empty store.
    pub fn new() -> MemoryStore {
        MemoryStore::default()
    }
}

impl SecretStore for MemoryStore {
    fn get(&self, account: &AccountKey) -> Result<Option<StoredToken>, SecretError> {
        Ok(self.secrets.lock().get(account).cloned())
    }

    fn set(&self, account: &AccountKey, token: &StoredToken) -> Result<(), SecretError> {
        self.secrets.lock().insert(account.clone(), token.clone());
        Ok(())
    }

    fn delete(&self, account: &AccountKey) -> Result<bool, SecretError> {
        Ok(self.secrets.lock().remove(account).is_some())
    }

    fn accounts(&self) -> Result<Vec<AccountKey>, SecretError> {
        Ok(self.secrets.lock().keys().cloned().collect())
    }
}
