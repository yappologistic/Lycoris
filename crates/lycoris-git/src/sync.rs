//! Network sync: fetch, pull, push and fetching a pull request's head.
//!
//! Every operation runs the user's `git` with `--progress`, so ssh config, credential helpers,
//! hooks and LFS behave as on the command line, and reports progress parsed from stderr. Each
//! takes the network environment as a separate [`GitEnv`]: the repository's own environment
//! plus what a [`credential::Listener`](crate::credential::Listener) adds for this operation
//! (askpass, the IPC socket, the credential helper for account hosts).
//!
//! Expected results are values: a rejected push is [`PushOutcome::Rejected`] with the reason
//! classified (a refused private email can be fixed with the
//! `private_email` helpers), a force push that would drop commits never integrated
//! locally is refused before git runs ([`RejectReason::Unintegrated`]), and a pull that needs
//! a decision or stopped on conflicts is a [`PullOutcome`] variant. [`GitError`](crate::GitError)
//! is left for real failures: the remote cannot be reached, authentication failed, git is
//! missing.
//!
//! None of these operations is destructive in the oplog sense: fetch and push move only
//! remote-tracking refs and the remote, and pull is recorded by the write queue as the merge or
//! rebase it performs.

mod fetch;
mod integrated;
mod porcelain;
mod private_email;
mod pull;
mod push;
mod rejection;

pub use fetch::{FetchOutcome, FetchRequest, FetchTarget, RefUpdate, RefUpdateKind};
pub use integrated::UnintegratedCommit;
pub use private_email::EmailCommit;
pub use pull::{PullMode, PullOutcome, PullRequest};
pub use push::{PushOutcome, PushPlan, PushRequest, PushRoute, PushedRef, PushedRefKind};
pub use rejection::{
    DetectedSecret, HookSide, RejectReason, detected_secrets, permission_denied, remotes_gone,
    unreachable_host,
};

use crate::{GitCommand, GitEnv, Repository};

/// How long, in seconds, an HTTP transfer may carry no data at all before git gives up on it
/// (`http.lowSpeedLimit` 1 byte per second for `http.lowSpeedTime`). A dead connection (a
/// laptop that slept, a network that changed) then fails instead of holding the operation
/// forever; a live one is never cut, since a server busy preparing a pack sends progress or
/// keep-alive packets every few seconds.
pub(crate) const STALLED_TRANSFER_SECONDS: u32 = 60;

impl Repository {
    /// A git command in the working directory with the network environment `net` in place of
    /// the repository's own, and the stalled-transfer limit
    /// ([`STALLED_TRANSFER_SECONDS`]) unless the user configured `http.lowSpeedLimit` or
    /// `http.lowSpeedTime` themselves.
    ///
    /// The `ext::` and `fd::` transports are refused even for a user who allows every protocol:
    /// an `ext::` URL is a command line, and a remote a repository's
    /// configuration names, or a URL pasted into "Add remote", would run it on the next fetch.
    pub(crate) fn network<'a>(&self, net: &GitEnv) -> GitCommand<'a> {
        let command = crate::submodule::REFUSED_TRANSPORTS.iter().fold(
            GitCommand::new(self.work_dir()).env(net),
            |command, (key, value)| command.config(*key, *value),
        );
        if self.low_speed_configured() {
            command
        } else {
            command
                .config("http.lowSpeedLimit", "1")
                .config("http.lowSpeedTime", STALLED_TRANSFER_SECONDS.to_string())
        }
    }

    /// Whether the user's configuration (any scope) sets a low-speed limit, read afresh.
    fn low_speed_configured(&self) -> bool {
        self.fresh_gix().is_ok_and(|repo| {
            let config = repo.config_snapshot();
            ["http.lowSpeedLimit", "http.lowSpeedTime"]
                .into_iter()
                .any(|key| config.string(key).is_some())
        })
    }
}
