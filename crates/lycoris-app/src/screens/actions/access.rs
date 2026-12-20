//! Whether the signed-in account may write to a repository, so the run detail offers
//! "Re-run", "Cancel run" and "Approve and run" only to people GitHub would let use them
//! (as github.com does: a reader's run page has none of them).
//!
//! The answer is the repository payload's `permissions` (push, maintain or admin), read once
//! per account and repository for the rest of the run. The pull request list reads the same
//! payload (to find a fork's parent) and records its answer here, so a repository whose
//! pull requests were listed first costs Actions no request. While it is being read the controls
//! stay hidden, so a reader never sees them flash. If it can't be read, or GitHub reports no
//! permissions, they show: a refused write explains itself, a missing button would not.
//!
//! The same payload names the repository's default branch, which the "Run workflow" form
//! starts on ([`RepoAccess::default_branch`]). It comes with the permissions read; when the
//! permissions were recorded by the pull request list instead, the form's first opening
//! reads the payload once.

use std::collections::{HashMap, HashSet};

use gpui::{App, AppContext as _, Context, Entity, Global, Task};
use lycoris_git::RemoteRepo;
use lycoris_github::{Fetched, Permissions};
use lycoris_store::AccountKey;

use crate::AppState;

/// What is known about writing to one repository.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Access {
    /// Being read from GitHub.
    Reading,
    /// Push, maintain or admin.
    Write,
    /// Read or triage only: no run controls.
    ReadOnly,
    /// GitHub didn't say (the read failed, or the payload had no permissions).
    Unknown,
}

impl Access {
    /// What the repository payload's `permissions` say.
    fn of(permissions: Option<Permissions>) -> Access {
        match permissions {
            Some(granted) if granted.push || granted.maintain || granted.admin => Access::Write,
            Some(_) => Access::ReadOnly,
            None => Access::Unknown,
        }
    }

    /// Whether run controls are offered.
    pub(crate) fn offers_writes(self) -> bool {
        matches!(self, Access::Write | Access::Unknown)
    }
}

/// What is known about a repository's default branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DefaultBranch {
    /// GitHub named it.
    Known(String),
    /// Being read from GitHub.
    Reading,
    /// GitHub didn't say (nobody is signed in, or the read failed).
    Unknown,
}

/// The answers of this run, by account and repository. Notifies when one arrives.
#[derive(Default)]
pub(crate) struct RepoAccess {
    known: HashMap<(AccountKey, RemoteRepo), Access>,
    /// Each repository's default branch, once its payload was read here.
    default_branches: HashMap<(AccountKey, RemoteRepo), String>,
    /// Repositories whose payload could not be read: not asked again this run.
    unreadable: HashSet<(AccountKey, RemoteRepo)>,
    reads: HashMap<(AccountKey, RemoteRepo), Task<()>>,
}

struct AccessGlobal(Entity<RepoAccess>);

impl Global for AccessGlobal {}

/// The app's [`RepoAccess`], made on first use.
pub(crate) fn repo_access(cx: &mut App) -> Entity<RepoAccess> {
    if let Some(global) = cx.try_global::<AccessGlobal>() {
        return global.0.clone();
    }
    let access = cx.new(|_| RepoAccess::default());
    cx.set_global(AccessGlobal(access.clone()));
    access
}

impl RepoAccess {
    /// What is known about `repo` for its account (the one bound to it, else its host's
    /// default); starts reading it when nothing is.
    pub(crate) fn access(&mut self, repo: &RemoteRepo, cx: &mut Context<'_, Self>) -> Access {
        let session = AppState::global(cx).session.read(cx);
        let Some(account) = session.account_for_repo(repo) else {
            return Access::Unknown;
        };
        let key = (account.key.clone(), repo.clone());
        if let Some(access) = self.known.get(&key) {
            return *access;
        }
        if self.reads.contains_key(&key) {
            return Access::Reading;
        }
        if self.read(key, cx) {
            Access::Reading
        } else {
            Access::Unknown
        }
    }

    /// The default branch of `repo`; starts reading its payload when nothing is known yet
    /// (also when the access was recorded from elsewhere, which names no branch).
    pub(crate) fn default_branch(
        &mut self,
        repo: &RemoteRepo,
        cx: &mut Context<'_, Self>,
    ) -> DefaultBranch {
        let session = AppState::global(cx).session.read(cx);
        let Some(account) = session.account_for_repo(repo) else {
            return DefaultBranch::Unknown;
        };
        let key = (account.key.clone(), repo.clone());
        if let Some(branch) = self.default_branches.get(&key) {
            return DefaultBranch::Known(branch.clone());
        }
        if self.unreadable.contains(&key) {
            return DefaultBranch::Unknown;
        }
        if self.reads.contains_key(&key) || self.read(key, cx) {
            DefaultBranch::Reading
        } else {
            DefaultBranch::Unknown
        }
    }

    /// Reads the repository payload of `key` once: its permissions and its default branch.
    /// Returns whether the read started (it cannot while the account has no client).
    fn read(&mut self, key: (AccountKey, RemoteRepo), cx: &mut Context<'_, Self>) -> bool {
        let Some(client) = AppState::global(cx)
            .session
            .read(cx)
            .client_for_account(&key.0)
        else {
            return false;
        };
        let read_key = key.clone();
        let task = cx.spawn(async move |this, cx| {
            let (_, repo) = &read_key;
            let (access, default_branch) = match client.repo(&repo.owner, &repo.name, None).await {
                Ok(Fetched::Fresh { value, .. }) => {
                    (Access::of(value.permissions), Some(value.default_branch))
                }
                Ok(Fetched::NotModified) => (Access::Unknown, None),
                Err(error) => {
                    tracing::debug!(%error, "reading the repository's permissions failed");
                    (Access::Unknown, None)
                }
            };
            this.update(cx, |this, cx| {
                this.reads.remove(&read_key);
                match default_branch {
                    Some(branch) => {
                        this.default_branches.insert(read_key.clone(), branch);
                    }
                    None => {
                        this.unreadable.insert(read_key.clone());
                    }
                }
                // What the pull request list recorded meanwhile is GitHub's own answer too.
                let known = this.known.entry(read_key).or_insert(access);
                if *known == Access::Unknown {
                    *known = access;
                }
                cx.notify();
            })
            .ok();
        });
        self.reads.insert(key, task);
        true
    }

    /// Records `permissions` from a repository payload read elsewhere (the pull request
    /// list's), for the account signed in to `repo`'s host.
    pub(crate) fn record(
        &mut self,
        repo: &RemoteRepo,
        permissions: Option<Permissions>,
        cx: &mut Context<'_, Self>,
    ) {
        let session = AppState::global(cx).session.read(cx);
        let Some(account) = session.account_for_repo(repo) else {
            return;
        };
        let key = (account.key.clone(), repo.clone());
        let access = Access::of(permissions);
        if access != Access::Unknown && self.known.get(&key) != Some(&access) {
            self.reads.remove(&key);
            self.known.insert(key, access);
            cx.notify();
        }
    }
}
