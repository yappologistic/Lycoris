//! Stacking a pull request on another one: which open pull request a branch is based on, as
//! far as Lycoris already knows, and the client that links the two. Shared by the create
//! dialog, which links right after creating, and the detail's stack map, which offers it for
//! a pull request that is in no stack.

use gpui::App;
use lycoris_git::RemoteRepo;
use lycoris_github::{Client, PullDetail, PullState, PullSummary, RepoRef};

use crate::AppState;

/// The open pull request of `repo` on `host` whose head is `branch` of `repo` itself, from
/// the list kept for the branch switcher; it costs no request. A stack never spans forks, so
/// a fork's branch of that name does not count.
pub(crate) fn pull_of_branch(
    host: &str,
    repo: &RepoRef,
    branch: &str,
    cx: &App,
) -> Option<PullSummary> {
    let sync = AppState::global(cx).sync.read(cx);
    let (listed_host, listed) = sync.open_pulls_repository()?;
    let same = |a: &RepoRef, b: &RepoRef| {
        a.owner.eq_ignore_ascii_case(&b.owner) && a.name.eq_ignore_ascii_case(&b.name)
    };
    if !listed_host.eq_ignore_ascii_case(host) || !same(listed, repo) {
        return None;
    }
    sync.open_pulls()
        .pulls
        .iter()
        .find(|pull| {
            pull.state == PullState::Open
                && pull.head.branch == branch
                && pull.head.repo.as_ref().is_some_and(|head| same(head, repo))
        })
        .cloned()
}

/// The number of the open pull request that `pull` of `repo` could be stacked on: `pull` is
/// open, in no stack, from the repository itself, and targets that one's branch. `None` for a
/// viewer who may not write to the repository.
pub(crate) fn joinable(repo: &RemoteRepo, pull: &PullDetail, cx: &App) -> Option<u64> {
    let possible = pull.state == PullState::Open
        && pull.stack.is_none()
        && !pull.cross_repository
        && pull.merge.viewer.merge;
    if !possible {
        return None;
    }
    let base = RepoRef::new(repo.owner.clone(), repo.name.clone());
    pull_of_branch(&repo.host, &base, &pull.base, cx)
        .map(|below| below.number)
        .filter(|below| *below != pull.number)
}

/// The client that writes to `repo`, with the repository as it names it; `None` signed out.
pub(crate) fn link_client(repo: &RemoteRepo, cx: &App) -> Option<(Client, RepoRef)> {
    let named = RepoRef::new(repo.owner.clone(), repo.name.clone());
    let client = AppState::global(cx)
        .session
        .read(cx)
        .client_for_hosted(&repo.host, &named)?;
    Some((client, named))
}

/// Why a pull request cannot go on #`below`: its stack goes on with #`top` already.
pub(crate) fn taken_words(below: u64, top: u64) -> String {
    format!(
        "#{below} already has a pull request on top of it in its stack, which ends in #{top}. \
         A stack can't branch: base this one on #{top} to add it."
    )
}
