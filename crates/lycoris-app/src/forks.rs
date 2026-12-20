//! Forks: "Fork and push…" after a push the account had no permission
//! for, and "Sync fork".
//!
//! # Fork and push
//!
//! When a push fails because the account may not write to the repository
//! ([`lycoris_git::permission_denied`]), the repository is read once from GitHub. If the
//! account can read it and its `permissions.push` is false, a banner offers "Fork and push…":
//! [`ForkDialog`] asks, shows the remotes as they will be, forks through the write queue,
//! waits for the fork while the dialog is open ([`lycoris_state::Forking`]), then changes the
//! remotes and pushes the branch with its upstream set, as one cancellable network job.
//!
//! # Sync fork
//!
//! A repository with an `upstream` remote beside `origin` on the same host is treated as a
//! fork of it (the layout "Fork and push…" makes, and the usual convention): no request is
//! spent on finding out. "Sync fork" asks GitHub to bring the fork's default branch up to
//! date with the parent, then fetches. When GitHub answers that the two conflict, a banner
//! offers to fetch `upstream` and move the local branch forward where that loses nothing.
//!
//! # Threading
//!
//! GitHub requests run on the background executor; remotes change and git pushes in a job on
//! the repository's queue.

mod dialog;
mod sync_fork;

use std::collections::HashMap;
use std::rc::Rc;

use bstr::ByteSlice as _;
use gpui::{App, AppContext as _, Entity, Global, actions};
use lycoris_git::{GitError, RemoteRepo};
use lycoris_github::{Fetched, Repo};
use lycoris_state::{JobError, NewNotice, Notice, NoticeAction, Placement, RepositoryModel};
use lycoris_store::{AccountKey, RepoId};

use crate::commands::{Availability, Category, Command, CommandRegistry};
use crate::notices::{self, HandlerKind};
use crate::sync::controller::account_for_remote;
use crate::{AppState, Shell};

pub use dialog::{ForkDialog, Layout};
pub use sync_fork::{SYNC_FORK, SYNC_LOCALLY_ACTION};

actions!(
    forks,
    [
        /// Brings the fork's default branch on GitHub up to date with its parent, then
        /// fetches.
        SyncFork,
    ]
);

/// The name of the custom notice action that opens [`ForkDialog`].
pub const FORK_ACTION: &str = "Fork and push…";

/// A push the remote refused for lack of permission, kept until the next one.
#[derive(Clone, Debug)]
pub(crate) struct Denied {
    /// The remote the push went to (`origin`).
    pub(crate) remote: String,
    /// The local branch that was pushed.
    pub(crate) branch: String,
    /// The repository behind the remote, as GitHub describes it.
    pub(crate) parent: Repo,
    /// The account that may not push there, and its login.
    pub(crate) account: AccountKey,
}

/// The denied push of each repository.
#[derive(Default)]
struct DeniedPushes(HashMap<RepoId, Denied>);

impl Global for DeniedPushes {}

/// Registers the banner buttons, [`SyncFork`] and its command.
pub(crate) fn init(cx: &mut App) {
    notices::register(
        HandlerKind::Custom(FORK_ACTION.into()),
        |notice, _, window, cx| {
            let Some((model, denied)) = denied_of(notice, cx) else {
                return;
            };
            Shell::open_dialog(window, cx, |window, cx| {
                ForkDialog::new(model, denied, window, cx)
            });
        },
        cx,
    );
    sync_fork::init(cx);
    cx.on_action(|_: &SyncFork, cx| sync_fork::run(cx));
    CommandRegistry::register(
        Command::new(SyncFork, SYNC_FORK, Category::Sync)
            .synonyms(&["update fork", "merge upstream"])
            .available(Availability::When(Rc::new(|_, cx| is_fork(cx)))),
        cx,
    );
}

/// The repository a banner is about and its denied push.
fn denied_of(notice: &Notice, cx: &App) -> Option<(Entity<RepositoryModel>, Denied)> {
    let repo = notice.scope?;
    let denied = cx.try_global::<DeniedPushes>()?.0.get(&repo)?.clone();
    let model = AppState::global(cx)
        .workspace
        .read(cx)
        .repositories()
        .iter()
        .find(|model| model.read(cx).id == repo)
        .cloned()?;
    Some((model, denied))
}

/// The hosted repository behind remote `name` of `model`'s repository (its fetch address).
pub(crate) fn remote_repo(
    model: &Entity<RepositoryModel>,
    name: &str,
    cx: &App,
) -> Option<RemoteRepo> {
    let snapshot = model.read(cx).snapshot()?;
    let remote = snapshot.remotes.iter().find(|remote| remote.name == name)?;
    lycoris_git::parse_remote_url(remote.fetch_url.as_bstr())
}

/// Whether the active repository looks like a fork: `origin` and `upstream` on one host.
pub(crate) fn is_fork(cx: &App) -> bool {
    AppState::global(cx)
        .workspace
        .read(cx)
        .active(cx)
        .is_some_and(|model| {
            match (
                remote_repo(model, "origin", cx),
                remote_repo(model, "upstream", cx),
            ) {
                (Some(origin), Some(upstream)) => origin.host == upstream.host,
                _ => false,
            }
        })
}

/// A push of `branch` to `remote` in `model`'s repository failed with `error`. When the
/// server refused it for lack of permission and GitHub says the account can read the
/// repository but not push to it, posts the banner that offers "Fork and push…". Anything
/// else is left to the failure the write queue already showed.
pub fn push_failed(
    model: &Entity<RepositoryModel>,
    remote: &str,
    branch: &str,
    error: &JobError<GitError>,
    cx: &mut App,
) {
    let JobError::Failed(error) = error else {
        return;
    };
    if !lycoris_git::permission_denied(error) {
        return;
    }
    let repo = model.read(cx).id;
    let (Some(snapshot), Some(hosted)) = (
        model.read(cx).snapshot().cloned(),
        remote_repo(model, remote, cx),
    ) else {
        return;
    };
    let Some(account) = account_for_remote(&snapshot, remote, cx) else {
        return;
    };
    let Some(client) = AppState::global(cx)
        .session
        .read(cx)
        .client_for_account(&account)
    else {
        return;
    };
    let (remote, branch) = (remote.to_owned(), branch.to_owned());
    let read =
        cx.background_spawn(async move { client.repo(&hosted.owner, &hosted.name, None).await });
    cx.spawn(async move |cx| {
        let parent = match read.await {
            Ok(Fetched::Fresh { value, .. }) => value,
            Ok(Fetched::NotModified) => return,
            Err(error) => {
                tracing::debug!(%error, "the refused repository could not be read");
                return;
            }
        };
        // Only a repository the account can read and not push to is worth forking; when
        // GitHub says it may push, the refusal has another cause (a rule, a stale token).
        if parent
            .permissions
            .is_none_or(|permissions| permissions.push)
        {
            return;
        }
        cx.update(|cx| {
            let title = format!("You don't have permission to push to {}.", parent.full_name);
            cx.default_global::<DeniedPushes>().0.insert(
                repo,
                Denied {
                    remote,
                    branch,
                    parent,
                    account,
                },
            );
            notices::post(
                NewNotice::warning(title)
                    .placement(Placement::Banner)
                    .primary(NoticeAction::Custom(FORK_ACTION.into()))
                    .scope(repo),
                cx,
            );
        });
    })
    .detach();
}
