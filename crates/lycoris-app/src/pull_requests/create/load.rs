//! What the create dialog reads before it can show a pull request: the repositories and
//! branches it can target, and (on the background executor) the commits, files and local
//! template of the comparison.
//!
//! The comparison is GitHub's: from the merge base of the base branch's remote-tracking
//! branch and the head commit to the head commit (`base...head`). It needs the base branch
//! fetched; without it the Changes tab offers to fetch.

use bstr::{BStr, ByteSlice as _};
use lycoris_diff::FileStatus;
use lycoris_git::{
    BranchKind, CommitSummary, DiffRequest, DiffTarget, FileSource, GitError, Interrupt, LogScope,
    Oid, Repository,
};
use lycoris_github::RepoRef;
use lycoris_state::RepoSnapshot;
use lycoris_ui::FileChange;

use super::prefill::{LOCAL_TEMPLATES, PullCommits};
use crate::pull_requests::context::remote_repo;

/// The commits read from the history walk per page.
const PAGE: usize = 100;

/// Branch names taken as the default branch until GitHub says which it is.
const LIKELY_DEFAULTS: &[&str] = &["main", "master", "trunk", "develop"];

/// A repository the pull request can be opened against.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BaseRepo {
    /// `owner/name` on the host.
    pub(crate) repo: RepoRef,
    /// The local remote pointing at it, when there is one; its remote-tracking branches are
    /// the branches offered.
    pub(crate) remote: Option<String>,
    /// Its default branch, once GitHub said (else guessed from the remote-tracking branches).
    pub(crate) default_branch: Option<String>,
}

/// The local remote whose URL points at `repo` on `host`.
pub(crate) fn remote_for(snapshot: &RepoSnapshot, host: &str, repo: &RepoRef) -> Option<String> {
    snapshot.remotes.iter().find_map(|remote| {
        let hosted = remote_repo(remote)?;
        (hosted.host == host && hosted.owner == repo.owner && hosted.name == repo.name)
            .then(|| remote.name.to_str_lossy().into_owned())
    })
}

/// The branches `remote` has, by name on the remote, sorted (its `HEAD` left out).
pub(crate) fn remote_branches(snapshot: &RepoSnapshot, remote: &str) -> Vec<String> {
    let mut names: Vec<String> = snapshot
        .branches
        .iter()
        .filter(|branch| branch.kind == BranchKind::Remote)
        .filter_map(|branch| {
            let rest = branch.name.strip_prefix(remote.as_bytes())?;
            let name = rest.strip_prefix(b"/")?.to_str_lossy().into_owned();
            (name != "HEAD").then_some(name)
        })
        .collect();
    names.sort();
    names
}

/// The default branch guessed from `branches` before GitHub answers.
pub(crate) fn likely_default(branches: &[String]) -> Option<String> {
    LIKELY_DEFAULTS
        .iter()
        .find(|candidate| branches.iter().any(|branch| branch == *candidate))
        .map(|name| (*name).to_owned())
}

/// The commit `remote`'s remote-tracking branch `branch` points at, when it was fetched.
pub(crate) fn tracking_tip(snapshot: &RepoSnapshot, remote: &str, branch: &str) -> Option<Oid> {
    let name = format!("{remote}/{branch}");
    snapshot
        .branches
        .iter()
        .find(|candidate| {
            candidate.kind == BranchKind::Remote && candidate.name.as_bstr() == name.as_bytes()
        })
        .map(|branch| branch.oid)
}

/// A file the pull request changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChangedFile {
    /// The path after the change (before, for a deleted file).
    pub(crate) path: String,
    /// What happened to it.
    pub(crate) change: FileChange,
    /// Lines added.
    pub(crate) added: usize,
    /// Lines removed.
    pub(crate) removed: usize,
}

/// The comparison of a base and a head commit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Comparison {
    /// Where the diff starts: the merge base, or the base tip for unrelated histories.
    pub(crate) from: Option<Oid>,
    /// The pull request's commits, newest first.
    pub(crate) commits: Vec<CommitSummary>,
    /// The only commit's message body, when there is exactly one commit.
    pub(crate) only_body: Option<String>,
    /// The files changed, in diff order.
    pub(crate) files: Vec<ChangedFile>,
}

/// Compares `head` with the base tip `base`: the commits on the head the base lacks, and the
/// files changed since their merge base. Blocking.
pub(crate) fn compare(
    repository: &Repository,
    base: Oid,
    head: Oid,
    interrupt: &Interrupt,
) -> Result<Comparison, GitError> {
    let merge_base = repository.merge_base(base, head)?;
    let mut collector = PullCommits::new(merge_base);
    let mut walk = repository.log_walk(&LogScope::Tips(vec![head]))?;
    loop {
        let page = walk.next_page(PAGE, interrupt)?;
        if !collector.take(&page.commits) || !page.has_more {
            break;
        }
    }
    let commits = collector.into_commits();
    let only_body = match commits.as_slice() {
        [only] => Some(
            repository
                .commit(only.oid)?
                .body
                .to_str_lossy()
                .into_owned(),
        ),
        _ => None,
    };
    let from = merge_base.unwrap_or(base);
    let diff = repository.diff(
        &DiffRequest::new(DiffTarget::Range { from, to: head }),
        interrupt,
    )?;
    let files = diff
        .files
        .iter()
        .filter_map(|file| {
            let path = file.path()?.to_str_lossy().into_owned();
            let stats = file.stats();
            Some(ChangedFile {
                path,
                change: file_change(file.status),
                added: stats.added,
                removed: stats.removed,
            })
        })
        .collect();
    Ok(Comparison {
        from: Some(from),
        commits,
        only_body,
        files,
    })
}

/// The first local pull request template in `head`, when it is not empty. Blocking.
pub(crate) fn local_template(repository: &Repository, head: Oid) -> Option<String> {
    LOCAL_TEMPLATES.iter().find_map(|path| {
        let bytes = repository
            .read_file(FileSource::Commit(head), BStr::new(path))
            .ok()?;
        let text = bytes.to_str_lossy().trim().to_owned();
        (!text.is_empty()).then_some(text)
    })
}

/// A diff status as the list's status letter.
fn file_change(status: FileStatus) -> FileChange {
    match status {
        FileStatus::Added => FileChange::Added,
        FileStatus::Deleted => FileChange::Deleted,
        FileStatus::Modified => FileChange::Modified,
        FileStatus::Renamed => FileChange::Renamed,
        FileStatus::Copied => FileChange::Copied,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_branch_is_guessed_from_common_names() {
        let branches = ["develop", "feature", "master"].map(str::to_owned);
        assert_eq!(likely_default(&branches), Some("master".to_owned()));
        assert_eq!(likely_default(&["feature".to_owned()]), None);
    }
}
