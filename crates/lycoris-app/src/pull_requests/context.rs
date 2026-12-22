//! Where the active repository stands on GitHub: which hosted repository it belongs to
//! ([`GitHubRepo`]), how its current branch is published ([`HeadBranch`]), and the branch
//! the sync service follows for the title-bar indicator ([`branch_target`]).
//!
//! Pure functions over a snapshot (and, for accounts, the session), cheap enough for the UI
//! thread.

use bstr::ByteSlice as _;
use gpui::{App, Entity};
use lycoris_git::{BranchKind, Oid, Remote, RemoteRepo, UpstreamState, parse_remote_url};
use lycoris_github::RepoRef;
use lycoris_state::{BranchTarget, RepoSnapshot, RepositoryModel, github_remote};

use crate::AppState;
use crate::sync::verb::{current_branch, default_remote, name_on_remote, remote_of};

/// A hosted repository and the local remote that points at it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GitHubRepo {
    /// The host (`github.com`).
    pub(crate) host: String,
    /// `owner/name` on the host.
    pub(crate) repo: RepoRef,
    /// The local remote's name (`origin`).
    pub(crate) remote: String,
}

impl GitHubRepo {
    /// Whether the user is signed in to this repository's host (signed-out accounts count:
    /// their cached data still shows, read-only).
    pub(crate) fn has_account(&self, cx: &App) -> bool {
        AppState::global(cx)
            .session
            .read(cx)
            .account_for_host(&self.host)
            .is_some()
    }
}

/// The hosted repository a remote points at.
pub(crate) fn remote_repo(remote: &Remote) -> Option<RemoteRepo> {
    let url = if remote.fetch_url.is_empty() {
        &remote.push_url
    } else {
        &remote.fetch_url
    };
    parse_remote_url(url.as_bstr())
}

/// The GitHub repository `snapshot` belongs to (`origin` when it is hosted, else the first
/// hosted remote by name), with the remote's name.
pub(crate) fn github_repo(snapshot: &RepoSnapshot) -> Option<GitHubRepo> {
    let hosted = github_remote(&snapshot.remotes)?;
    let remote = snapshot
        .remotes
        .iter()
        .find(|remote| remote_repo(remote).as_ref() == Some(&hosted))?;
    Some(GitHubRepo {
        host: hosted.host,
        repo: RepoRef::new(hosted.owner, hosted.name),
        remote: remote.name.to_str_lossy().into_owned(),
    })
}

/// The active repository and its GitHub remote, when they are `repo`.
pub(crate) fn clone_of(
    repo: &RemoteRepo,
    cx: &App,
) -> Option<(Entity<RepositoryModel>, GitHubRepo)> {
    let model = AppState::global(cx).workspace.read(cx).active(cx)?.clone();
    let github = github_repo(model.read(cx).snapshot()?)?;
    let same = github.host.eq_ignore_ascii_case(&repo.host)
        && github.repo.owner.eq_ignore_ascii_case(&repo.owner)
        && github.repo.name.eq_ignore_ascii_case(&repo.name);
    same.then_some((model, github))
}

/// The current branch, as a pull request sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HeadBranch {
    /// The local branch name.
    pub(crate) local: String,
    /// Its tip.
    pub(crate) oid: Oid,
    /// Where it is published, when its upstream exists.
    pub(crate) pushed: Option<PushedBranch>,
}

/// A branch's upstream on a remote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PushedBranch {
    /// The remote's name.
    pub(crate) remote: String,
    /// The branch's name there.
    pub(crate) branch: String,
    /// The remote-tracking branch's commit: what was last pushed or fetched.
    pub(crate) oid: Option<Oid>,
    /// Local commits not pushed yet.
    pub(crate) ahead: usize,
    /// The hosted repository the remote points at, when it is hosted.
    pub(crate) repo: Option<RemoteRepo>,
}

impl HeadBranch {
    /// Whether creating a pull request must push first: never published, or ahead.
    pub(crate) fn needs_push(&self) -> bool {
        self.pushed.as_ref().is_none_or(|pushed| pushed.ahead > 0)
    }

    /// The remote a push for the pull request goes to: the upstream's, else `origin`.
    pub(crate) fn push_remote<'a>(&'a self, snapshot: &'a RepoSnapshot) -> Option<String> {
        match &self.pushed {
            Some(pushed) => Some(pushed.remote.clone()),
            None => default_remote(&snapshot.remotes).map(|remote| remote.name.to_string()),
        }
    }

    /// The branch's name on GitHub: the upstream's name, else the local name it will be
    /// published under.
    pub(crate) fn remote_name(&self) -> &str {
        self.pushed
            .as_ref()
            .map_or(self.local.as_str(), |pushed| pushed.branch.as_str())
    }
}

/// The current branch with its upstream, when `HEAD` is on a branch with a commit. An
/// upstream whose remote branch is gone counts as unpublished.
pub(crate) fn head_branch(snapshot: &RepoSnapshot) -> Option<HeadBranch> {
    let name = snapshot.head.branch_name()?;
    let oid = snapshot.head.oid()?;
    let branch = current_branch(&snapshot.branches, name)?;
    let pushed = branch.upstream.as_ref().and_then(|upstream| {
        let UpstreamState::Tracking(counts) = upstream.state else {
            return None;
        };
        let remote = remote_of(upstream.name.as_bstr(), &snapshot.remotes)?;
        let on_remote = name_on_remote(upstream.name.as_bstr(), remote)?;
        let tracking = snapshot
            .branches
            .iter()
            .find(|candidate| {
                candidate.kind == BranchKind::Remote && candidate.full_name == upstream.full_name
            })
            .map(|tracking| tracking.oid);
        Some(PushedBranch {
            remote: remote.name.to_str_lossy().into_owned(),
            branch: on_remote.to_str_lossy().into_owned(),
            oid: tracking,
            ahead: counts.ahead,
            repo: remote_repo(remote),
        })
    });
    Some(HeadBranch {
        local: name.to_str_lossy().into_owned(),
        oid,
        pushed,
    })
}

/// The branch the title-bar indicator follows: the current branch's upstream when it lives
/// in a hosted repository on a host with an account. `None` (nothing shown, nothing sent)
/// for a detached or unpublished branch, a repository without a hosted remote, or no
/// account.
pub(crate) fn branch_target(snapshot: &RepoSnapshot, cx: &App) -> Option<BranchTarget> {
    let head = head_branch(snapshot)?;
    let pushed = head.pushed?;
    let hosted = pushed.repo?;
    let session = AppState::global(cx).session.read(cx);
    session.account_for_host(&hosted.host)?;
    Some(BranchTarget {
        host: hosted.host,
        repo: RepoRef::new(hosted.owner, hosted.name),
        branch: pushed.branch,
        pushed: pushed.oid.map(|oid| oid.to_string()),
    })
}

/// The branch name as a pull request title: the last path segment with `-` and `_` read as
/// spaces and the first letter capitalised (`feature/fix-login_page` → "Fix login page").
pub(crate) fn humanize_branch(name: &str) -> String {
    let last = name.rsplit('/').next().unwrap_or(name);
    let words = last.replace(['-', '_'], " ");
    let words = words.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = words.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => name.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branch_names_read_as_titles() {
        assert_eq!(humanize_branch("feature/fix-login_page"), "Fix login page");
        assert_eq!(humanize_branch("ünïcode--name"), "Ünïcode name");
        assert_eq!(humanize_branch("main"), "Main");
        assert_eq!(humanize_branch("feature/"), "feature/");
    }
}
