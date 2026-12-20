//! [`AccountIdentities`]: what GitHub knows about each signed-in account's identity, its
//! email addresses and public signing keys, read once per run.
//!
//! # When GitHub is asked
//!
//! [`AccountIdentities::load`] asks at most once per account per run of the app: the app
//! calls it at idle after the Changes screen first shows ("once per account per
//! run, at idle after Changes first shows"). It makes three requests, one after the other:
//! `GET /user/emails`, `GET /users/{login}/gpg_keys` and `GET /users/{login}/ssh_signing_keys`.
//! Nothing polls, nothing is cached across runs (the answers are small and may change with
//! a key upload), and nothing is asked while the window is hidden; a later `load` asks then.
//!
//! # What is known
//!
//! [`AccountIdentities::identity`] gives each list once it arrived; a list that is not known
//! (asking, failed, or not this token's to read) is `None`, and the check that needs it says
//! nothing. `GET /user/emails` needs the `user:email` scope: a token without it is answered
//! 403 or 404, which hides the email check for the account for the run (the capability rule,
//! logged once).
//!
//! A failure (offline, rate limit) leaves the list unknown, and is not asked again in this
//! run: these checks are advice, never worth a retry loop.
//!
//! # Threading
//!
//! The model lives on the UI thread; requests run on the background executor. One per app.

use std::collections::HashMap;

use gpui::{AppContext as _, Context, Entity, Task};
use lycoris_github::{AccountEmail, ApiError, GpgKey, SshSigningKey};
use lycoris_store::AccountKey;

use super::scope::WindowActivity;
use crate::session::Session;

/// What is known about one account; each list is `None` until it arrived (module docs).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AccountIdentity {
    /// The account's email addresses; `None` also when the token may not read them.
    pub emails: Option<Vec<AccountEmail>>,
    /// The account's public GPG keys.
    pub gpg_keys: Option<Vec<GpgKey>>,
    /// The account's public SSH signing keys.
    pub ssh_signing_keys: Option<Vec<SshSigningKey>>,
}

/// One account's reads this run.
struct Entry {
    identity: AccountIdentity,
    /// The reads in flight; `None` once they ended.
    _task: Option<Task<()>>,
}

/// The identities read this run, by account.
pub struct AccountIdentities {
    session: Entity<Session>,
    activity: Entity<WindowActivity>,
    accounts: HashMap<AccountKey, Entry>,
}

impl std::fmt::Debug for AccountIdentities {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountIdentities")
            .field("accounts", &self.accounts.len())
            .finish_non_exhaustive()
    }
}

impl AccountIdentities {
    /// Nothing known yet. Reads go through `session`'s clients and wait while `activity`
    /// says the window is hidden.
    pub fn new(session: Entity<Session>, activity: Entity<WindowActivity>) -> AccountIdentities {
        AccountIdentities {
            session,
            activity,
            accounts: HashMap::new(),
        }
    }

    /// What is known about `account`; `None` before [`load`](Self::load) asked.
    pub fn identity(&self, account: &AccountKey) -> Option<&AccountIdentity> {
        self.accounts.get(account).map(|entry| &entry.identity)
    }

    /// Asks GitHub about `account` unless this run already did (module docs). Notifies when
    /// the answers arrive.
    pub fn load(&mut self, account: &AccountKey, cx: &mut Context<'_, Self>) {
        if self.accounts.contains_key(account) || !self.activity.read(cx).visible() {
            return;
        }
        let Some(client) = self.session.read(cx).client_for_account(account) else {
            return;
        };
        let login = account.login.clone();
        let key = account.clone();
        let task = cx.spawn(async move |this, cx| {
            let identity = cx
                .background_spawn(async move {
                    let emails = match client.account_emails().await {
                        Ok(emails) => Some(emails),
                        Err(error) if is_hidden(&error) => {
                            tracing::info!(
                                %error,
                                "the token may not read the account's emails; the commit email check is off"
                            );
                            None
                        }
                        Err(error) => {
                            tracing::debug!(%error, "account emails not read");
                            None
                        }
                    };
                    let gpg_keys = client
                        .gpg_keys(&login)
                        .await
                        .inspect_err(|error| tracing::debug!(%error, "GPG keys not read"))
                        .ok();
                    let ssh_signing_keys = client
                        .ssh_signing_keys(&login)
                        .await
                        .inspect_err(|error| tracing::debug!(%error, "SSH signing keys not read"))
                        .ok();
                    AccountIdentity {
                        emails,
                        gpg_keys,
                        ssh_signing_keys,
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                this.accounts.insert(
                    key,
                    Entry {
                        identity,
                        _task: None,
                    },
                );
                cx.notify();
            })
            .ok();
        });
        self.accounts.insert(
            account.clone(),
            Entry {
                identity: AccountIdentity::default(),
                _task: Some(task),
            },
        );
    }
}

/// Whether `error` says the list is not this token's to read.
fn is_hidden(error: &ApiError) -> bool {
    match error {
        ApiError::NotFound => true,
        ApiError::Http { status, .. } => status.as_u16() == 403,
        _ => false,
    }
}
