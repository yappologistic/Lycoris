//! [`SavedReplies`]: each account's saved replies, read from GitHub once per run and kept
//! in memory for the composer's picker.
//!
//! - **Once per account per run.** [`SavedReplies::load`] sends the one request
//!   ([`Client::saved_replies`](lycoris_github::Client::saved_replies)) the first time it
//!   is called for an account and does nothing after that, whether GitHub answered, is
//!   still answering or failed. Nothing is polled and nothing is stored on disk: the next
//!   run reads them again.
//! - **From memory.** [`SavedReplies::state`] answers at once, so a picker draws its first
//!   frame without waiting; the entity notifies when an answer arrives.
//! - **Failures.** A failed read (offline, an Enterprise Server without saved replies) is
//!   remembered as [`SavedRepliesState::Failed`]. Only [`SavedReplies::retry`], which the
//!   picker calls when the user opens it, asks again.
//! - **Accounts.** The list belongs to an account, not to a repository; signing out forgets
//!   nothing, and another account's replies are never shown for this one.
//!
//! ```ignore
//! // First focus of a composer, at idle:
//! replies.update(cx, |replies, cx| replies.load(&account, cx));
//! // The picker, every frame:
//! match replies.read(cx).state(&account) {
//!     SavedRepliesState::Read(replies) => { /* rows */ }
//!     SavedRepliesState::Reading | SavedRepliesState::Unread => { /* "Loading…" */ }
//!     SavedRepliesState::Failed => { /* "Couldn't load saved replies." */ }
//! }
//! ```

use std::collections::HashMap;
use std::sync::Arc;

use gpui::{Context, Entity, Task};
use lycoris_github::{ApiError, SavedReply};
use lycoris_store::AccountKey;

use crate::session::Session;

/// What is known of one account's saved replies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SavedRepliesState {
    /// Never asked for this run.
    Unread,
    /// The request is on its way.
    Reading,
    /// GitHub's answer, most recently changed first; possibly empty.
    Read(Arc<[SavedReply]>),
    /// The request failed, or the account has no client (signed out).
    Failed,
}

enum Entry {
    /// The request in flight; dropped with the entity.
    Reading(#[expect(dead_code, reason = "held so the request is not cancelled")] Task<()>),
    Read(Arc<[SavedReply]>),
    Failed,
}

/// Every account's saved replies (module docs). One per app.
pub struct SavedReplies {
    session: Entity<Session>,
    accounts: HashMap<AccountKey, Entry>,
}

impl std::fmt::Debug for SavedReplies {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SavedReplies")
            .field("accounts", &self.accounts.len())
            .finish_non_exhaustive()
    }
}

impl SavedReplies {
    /// Nothing read yet; requests go through `session`'s accounts.
    pub fn new(session: Entity<Session>) -> SavedReplies {
        SavedReplies {
            session,
            accounts: HashMap::new(),
        }
    }

    /// What memory has for `account`. Never sends anything.
    pub fn state(&self, account: &AccountKey) -> SavedRepliesState {
        match self.accounts.get(account) {
            None => SavedRepliesState::Unread,
            Some(Entry::Reading(_)) => SavedRepliesState::Reading,
            Some(Entry::Read(replies)) => SavedRepliesState::Read(replies.clone()),
            Some(Entry::Failed) => SavedRepliesState::Failed,
        }
    }

    /// Reads `account`'s saved replies unless that was already started this run (module
    /// docs). Returns at once; the entity notifies when the answer is in.
    pub fn load(&mut self, account: &AccountKey, cx: &mut Context<'_, Self>) {
        if self.accounts.contains_key(account) {
            return;
        }
        let Some(client) = self.session.read(cx).client_for_account(account) else {
            self.accounts.insert(account.clone(), Entry::Failed);
            cx.notify();
            return;
        };
        let key = account.clone();
        let task = cx.spawn(async move |this, cx| {
            let answer = client.saved_replies().await;
            let _ = this.update(cx, |this, cx| {
                let entry = match answer {
                    Ok(replies) => Entry::Read(replies.into()),
                    // An older Enterprise Server without saved replies: none, not a failure
                    // (`lycoris_github::saved_replies` module docs).
                    Err(ApiError::Unsupported { .. }) => Entry::Read(Vec::new().into()),
                    Err(error) => {
                        tracing::debug!(host = %key.host, %error, "reading saved replies failed");
                        Entry::Failed
                    }
                };
                this.accounts.insert(key, entry);
                cx.notify();
            });
        });
        self.accounts.insert(account.clone(), Entry::Reading(task));
        cx.notify();
    }

    /// [`Self::load`], asking again when the read of this run failed. For an explicit user
    /// action (opening the picker), never for a timer or a focus change.
    pub fn retry(&mut self, account: &AccountKey, cx: &mut Context<'_, Self>) {
        if matches!(self.accounts.get(account), Some(Entry::Failed)) {
            self.accounts.remove(account);
        }
        self.load(account, cx);
    }
}
