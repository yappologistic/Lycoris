//! Forks: [`Forking`] creates a fork and waits until GitHub has it, and
//! [`sync_fork`] brings a fork's branch up to date with its parent.
//!
//! # Creating a fork
//!
//! The fork is one write through [`GitHubWrites`]: sent once, never retried. GitHub answers
//! at once and creates the fork's git data afterwards, so [`Forking`] then asks for the fork
//! every [`FORK_POLL_INTERVAL`] until it answers, for at most [`FORK_POLL_LIMIT`].
//!
//! The wait lives in the [`Forking`] entity and nowhere else: the dialog that shows the
//! progress owns the entity, and dropping it (the dialog closed) or [`Forking::cancel`] stops
//! the requests. Nothing polls without it.
//!
//! # Threading
//!
//! The entity lives on the UI thread; requests run on the background executor.

use std::time::Duration;

use gpui::{AppContext as _, Context, Entity, Task};
use lycoris_github::{FromBody as _, NewFork, Repo, RepoRef, SyncFork, SyncOutcome};
use lycoris_store::{AccountKey, RepoId};

use super::writes::{GitHubWrites, NewWrite, WriteError};
use crate::session::Session;

/// How long [`Forking`] waits between two looks for the new fork.
pub const FORK_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// How long [`Forking`] keeps looking for the new fork before it gives up.
pub const FORK_POLL_LIMIT: Duration = Duration::from_secs(60);

/// Where a fork stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForkState {
    /// The request to fork is on its way.
    Requesting,
    /// GitHub accepted it and is creating the fork; `looks` requests have asked for it.
    Creating {
        /// The fork as GitHub described it when it accepted.
        fork: Box<Repo>,
        /// How many times the fork was asked for so far.
        looks: u32,
    },
    /// The fork exists and answers.
    Ready(Box<Repo>),
    /// GitHub refused to fork; the sentence to show.
    Refused(String),
    /// The fork was accepted but did not answer within [`FORK_POLL_LIMIT`].
    TimedOut(Box<Repo>),
    /// Stopped by the user before it was ready.
    Cancelled,
}

impl ForkState {
    /// Whether requests may still be made for this fork.
    pub fn is_running(&self) -> bool {
        matches!(self, ForkState::Requesting | ForkState::Creating { .. })
    }
}

/// One fork being created (module docs).
pub struct Forking {
    state: ForkState,
    /// The request and the wait; dropped to stop them.
    task: Option<Task<()>>,
}

impl std::fmt::Debug for Forking {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Forking")
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

impl Forking {
    /// Forks `parent` as `account` (into the account, under the parent's name) and waits for
    /// the fork. `repo` is the local repository it is for, kept with the write's record.
    pub fn start(
        session: Entity<Session>,
        writes: &Entity<GitHubWrites>,
        account: AccountKey,
        parent: &RepoRef,
        repo: Option<RepoId>,
        cx: &mut Context<'_, Self>,
    ) -> Forking {
        let mut write = NewWrite::new(
            account.clone(),
            format!("Fork {parent}"),
            NewFork::default().request(parent),
        );
        write.repo = repo;
        let sent = writes.update(cx, |writes, cx| writes.submit(write, cx));
        let task = cx.spawn(async move |this, cx| {
            let fork = match sent.result.await {
                Ok(body) => match Repo::from_body(&body) {
                    Ok(fork) => fork,
                    Err(error) => {
                        tracing::warn!(%error, "the fork's description is unreadable");
                        this.update(cx, |this, cx| {
                            this.finish(
                                ForkState::Refused(
                                    "GitHub's answer about the fork couldn't be read.".to_owned(),
                                ),
                                cx,
                            );
                        })
                        .ok();
                        return;
                    }
                },
                Err(error) => {
                    this.update(cx, |this, cx| {
                        this.finish(ForkState::Refused(error.to_string()), cx);
                    })
                    .ok();
                    return;
                }
            };
            let alive = this.update(cx, |this, cx| {
                this.state = ForkState::Creating {
                    fork: Box::new(fork.clone()),
                    looks: 0,
                };
                cx.notify();
            });
            if alive.is_err() {
                return;
            }
            let mut waited = Duration::ZERO;
            while waited < FORK_POLL_LIMIT {
                cx.background_executor().timer(FORK_POLL_INTERVAL).await;
                waited += FORK_POLL_INTERVAL;
                let client =
                    session.read_with(cx, |session, _| session.client_for_account(&account));
                // Signed out while waiting: nothing can ask for the fork any more.
                let Some(client) = client else {
                    break;
                };
                let (owner, name) = (fork.full_name.owner.clone(), fork.full_name.name.clone());
                let looked = cx
                    .background_spawn(async move { client.repo(&owner, &name, None).await })
                    .await;
                let ready = match looked {
                    Ok(lycoris_github::Fetched::Fresh { value, .. }) => Some(value),
                    Ok(lycoris_github::Fetched::NotModified) => None,
                    Err(error) => {
                        tracing::debug!(%error, "the fork does not answer yet");
                        None
                    }
                };
                let alive = this.update(cx, |this, cx| {
                    if let Some(ready) = ready {
                        this.finish(ForkState::Ready(Box::new(ready)), cx);
                        true
                    } else {
                        if let ForkState::Creating { looks, .. } = &mut this.state {
                            *looks += 1;
                        }
                        cx.notify();
                        false
                    }
                });
                match alive {
                    Ok(false) => {}
                    Ok(true) | Err(_) => return,
                }
            }
            this.update(cx, |this, cx| {
                this.finish(ForkState::TimedOut(Box::new(fork)), cx);
            })
            .ok();
        });
        Forking {
            state: ForkState::Requesting,
            task: Some(task),
        }
    }

    /// Where the fork stands.
    pub fn state(&self) -> &ForkState {
        &self.state
    }

    /// Stops waiting: no further request is made. A fork GitHub already accepted still
    /// appears on GitHub.
    pub fn cancel(&mut self, cx: &mut Context<'_, Self>) {
        if self.state.is_running() {
            // Dropping the task is what stops the requests.
            self.task = None;
            self.finish(ForkState::Cancelled, cx);
        }
    }

    /// Records the end state. Called by the task as its last step (it returns right after),
    /// and by [`cancel`](Self::cancel).
    fn finish(&mut self, state: ForkState, cx: &mut Context<'_, Self>) {
        self.state = state;
        cx.notify();
    }
}

/// Brings `branch` of the fork `fork` up to date with its parent on GitHub: one write as
/// `account`, sent once. A conflict comes back as [`WriteError::Changed`].
pub fn sync_fork(
    writes: &Entity<GitHubWrites>,
    account: AccountKey,
    fork: &RepoRef,
    branch: &str,
    repo: Option<RepoId>,
    cx: &mut gpui::App,
) -> Task<Result<SyncOutcome, WriteError>> {
    let sync = SyncFork {
        branch: branch.to_owned(),
    };
    let mut write = NewWrite::new(account, format!("Sync {fork}"), sync.request(fork));
    write.repo = repo;
    let sent = writes.update(cx, |writes, cx| writes.submit(write, cx));
    cx.spawn(async move |_| {
        let body = sent.result.await?;
        SyncOutcome::from_body(&body).map_err(|error| WriteError::Refused(error.to_string()))
    })
}
