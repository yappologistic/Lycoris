//! [`SecretStore`] on the desktop's Secret Service, through `oo7`.

use std::collections::HashMap;
use std::sync::Arc;

use futures::executor::block_on;
use parking_lot::Mutex;

use crate::secrets::{AccountKey, SecretError, SecretStore, StoredToken};

/// The `application` attribute on every item Lycoris creates (the app ID).
const APPLICATION: &str = "dev.lycoris.Lycoris";
/// The `kind` attribute: an account's GitHub credential.
const KIND: &str = "github-token";

/// Secrets in the Secret Service's default collection (GNOME Keyring, `KeePassXC`, ...).
///
/// Items carry the attributes `application`, `kind`, `host` and `login`, and a label such
/// as "Lycoris: GitHub (github.com, @octo)" that the keyring's own UI shows.
///
/// Connecting is lazy: [`KeyringStore::new`] does no D-Bus work. The first call connects,
/// and fails with [`SecretError::Unavailable`] when no Secret Service runs; the caller then
/// falls back to a session-only [`MemoryStore`](crate::MemoryStore) (there is no plaintext
/// fallback). A locked collection is unlocked on the first call that needs a secret, which
/// may show the keyring's own unlock prompt; never call it at startup.
///
/// Every method blocks the calling thread on D-Bus; call from background tasks only.
#[derive(Debug, Default)]
pub struct KeyringStore {
    keyring: Mutex<Option<Arc<oo7::Keyring>>>,
}

impl KeyringStore {
    /// A store that connects on first use.
    pub fn new() -> KeyringStore {
        KeyringStore::default()
    }

    /// The connected keyring, connecting on the first call. The lock is not held while
    /// connecting; if two threads race, both connections work and the first stored wins.
    fn keyring(&self) -> Result<Arc<oo7::Keyring>, SecretError> {
        if let Some(keyring) = self.keyring.lock().as_ref() {
            return Ok(Arc::clone(keyring));
        }
        let connected = block_on(oo7::Keyring::new())
            .map(Arc::new)
            .map_err(|error| SecretError::Unavailable(Box::new(error)))?;
        Ok(Arc::clone(self.keyring.lock().get_or_insert(connected)))
    }

    /// The keyring, unlocked (prompting the user if the collection is locked).
    fn unlocked_keyring(&self) -> Result<Arc<oo7::Keyring>, SecretError> {
        let keyring = self.keyring()?;
        if block_on(keyring.is_locked()).map_err(backend_error)? {
            block_on(keyring.unlock()).map_err(backend_error)?;
        }
        Ok(keyring)
    }
}

impl SecretStore for KeyringStore {
    fn get(&self, account: &AccountKey) -> Result<Option<StoredToken>, SecretError> {
        let keyring = self.unlocked_keyring()?;
        let items = block_on(keyring.search_items(&attributes(account))).map_err(backend_error)?;
        let Some(item) = items.first() else {
            return Ok(None);
        };
        if block_on(item.is_locked()).map_err(backend_error)? {
            block_on(item.unlock()).map_err(backend_error)?;
        }
        let secret = block_on(item.secret()).map_err(backend_error)?;
        let text =
            String::from_utf8(secret.as_bytes().to_vec()).map_err(|_| SecretError::NotText {
                account: account.clone(),
            })?;
        Ok(Some(StoredToken::new(text)))
    }

    fn set(&self, account: &AccountKey, token: &StoredToken) -> Result<(), SecretError> {
        let keyring = self.unlocked_keyring()?;
        let label = format!("Lycoris: GitHub ({}, @{})", account.host, account.login);
        let secret = oo7::Secret::text(token.expose());
        block_on(keyring.create_item(&label, &attributes(account), secret, true))
            .map_err(backend_error)
    }

    fn delete(&self, account: &AccountKey) -> Result<bool, SecretError> {
        let keyring = self.unlocked_keyring()?;
        let attributes = attributes(account);
        let found = block_on(keyring.search_items(&attributes)).map_err(backend_error)?;
        if found.is_empty() {
            return Ok(false);
        }
        block_on(keyring.delete(&attributes)).map_err(backend_error)?;
        Ok(true)
    }

    fn accounts(&self) -> Result<Vec<AccountKey>, SecretError> {
        let keyring = self.unlocked_keyring()?;
        let ours = [("application", APPLICATION), ("kind", KIND)];
        let items = block_on(keyring.search_items(&ours)).map_err(backend_error)?;
        let mut accounts = Vec::with_capacity(items.len());
        for item in &items {
            let mut attributes: HashMap<String, String> =
                block_on(item.attributes()).map_err(backend_error)?;
            if let (Some(host), Some(login)) =
                (attributes.remove("host"), attributes.remove("login"))
            {
                accounts.push(AccountKey { host, login });
            }
        }
        accounts.sort();
        accounts.dedup();
        Ok(accounts)
    }
}

/// The attributes that identify `account`'s item.
fn attributes(account: &AccountKey) -> [(&str, &str); 4] {
    [
        ("application", APPLICATION),
        ("kind", KIND),
        ("host", account.host.as_str()),
        ("login", account.login.as_str()),
    ]
}

fn backend_error(error: oo7::Error) -> SecretError {
    match error {
        oo7::Error::DBus(oo7::dbus::Error::Dismissed) => SecretError::Dismissed,
        other => SecretError::Backend(Box::new(other)),
    }
}
