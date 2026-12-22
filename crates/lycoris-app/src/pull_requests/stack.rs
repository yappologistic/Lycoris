//! Stacking a pull request on another one: which open pull request a branch is based on, from
//! what Lycoris already knows or from GitHub, and the client that links the two. Shared by
//! the create dialog, which links right after creating, and the detail's stack map, which
//! offers it for a pull request that is in no stack.

use gpui::App;
use lycoris_git::RemoteRepo;
use lycoris_github::{ApiError, Client, Fetched, PullDetail, PullState, PullSummary, RepoRef};

use crate::AppState;

/// Whether `a` and `b` name one repository of a host: GitHub ignores the case of both parts.
fn same_repo(a: &RepoRef, b: &RepoRef) -> bool {
    a.owner.eq_ignore_ascii_case(&b.owner) && a.name.eq_ignore_ascii_case(&b.name)
}

/// Whether `pull` is open and comes from `branch` of `repo` itself. A stack never spans forks,
/// so a fork's branch of that name does not count.
pub(crate) fn is_open_from(pull: &PullSummary, repo: &RepoRef, branch: &str) -> bool {
    pull.state == PullState::Open
        && pull.head.branch == branch
        && pull
            .head
            .repo
            .as_ref()
            .is_some_and(|head| same_repo(head, repo))
}

/// The open pull requests of `repo` on `host` listed for the branch switcher; `None` while it
/// lists another repository's.
pub(crate) fn listed_pulls<'a>(
    host: &str,
    repo: &RepoRef,
    cx: &'a App,
) -> Option<&'a [PullSummary]> {
    let sync = AppState::global(cx).sync.read(cx);
    let (listed_host, listed) = sync.open_pulls_repository()?;
    (listed_host.eq_ignore_ascii_case(host) && same_repo(listed, repo))
        .then(|| sync.open_pulls().pulls.as_slice())
}

/// The open pull request of `repo` on `host` whose head is `branch` of `repo` itself, from
/// the list kept for the branch switcher; it costs no request.
pub(crate) fn pull_of_branch(
    host: &str,
    repo: &RepoRef,
    branch: &str,
    cx: &App,
) -> Option<PullSummary> {
    listed_pulls(host, repo, cx)?
        .iter()
        .find(|pull| is_open_from(pull, repo, branch))
        .cloned()
}

/// [`pull_of_branch`], asked of GitHub: one request.
pub(crate) async fn ask_pull_of_branch(
    client: &Client,
    repo: &RepoRef,
    branch: &str,
) -> Result<Option<PullSummary>, ApiError> {
    Ok(match client.pulls_for_branch(repo, branch, None).await? {
        Fetched::Fresh { value, .. } => value
            .into_iter()
            .find(|pull| is_open_from(pull, repo, branch)),
        // Only an ETag is answered so, and none was sent.
        Fetched::NotModified => None,
    })
}

/// Whether `pull` could be stacked on the pull request its base belongs to, if that has one:
/// it is open, in no stack and from the repository itself, and the viewer may write there.
pub(crate) fn can_join(pull: &PullDetail) -> bool {
    pull.state == PullState::Open
        && pull.stack.is_none()
        && !pull.cross_repository
        && pull.merge.viewer.merge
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

#[cfg(test)]
mod tests {
    use lycoris_github::PullHead;

    use super::*;

    /// GitHub answers with the names as their owner wrote them, a remote's address may not:
    /// only the branch's case tells two apart.
    #[test]
    fn a_repository_is_the_same_in_any_case_and_a_branch_is_not() {
        let pull = PullSummary {
            number: 12,
            title: "Add the widget".to_owned(),
            state: PullState::Open,
            draft: false,
            url: "https://github.com/Ada/Widgets/pull/12".to_owned(),
            author: None,
            base: "main".to_owned(),
            head: PullHead {
                branch: "feature".to_owned(),
                sha: "a".repeat(40),
                repo: Some(RepoRef::new("Ada", "Widgets")),
            },
            updated_at: chrono::DateTime::UNIX_EPOCH,
            maintainer_can_modify: None,
            review_decision: None,
            checks: None,
        };
        let repo = RepoRef::new("ada", "widgets");
        assert!(is_open_from(&pull, &repo, "feature"));
        assert!(!is_open_from(&pull, &repo, "Feature"));
        assert!(!is_open_from(
            &pull,
            &RepoRef::new("mona", "widgets"),
            "feature"
        ));
    }
}
