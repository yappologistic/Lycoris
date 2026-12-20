//! "Resolve conflicts" for an open pull request that conflicts with its base.
//!
//! When the pull request is checked out here (the active repository's current branch tracks
//! the head branch on the head repository) and that working tree holds the conflicts (the
//! base was merged in and stopped), the button opens the first conflicted file with content
//! on both sides in the [`ConflictEditor`]. Otherwise it opens the pull request's conflicts
//! page on GitHub, as github.com's own button does: the conflicts exist only there until
//! the base is merged in locally.

use bstr::{BString, ByteSlice as _};
use gpui::App;
use lycoris_github::{MergeFacts, MergeStateStatus, Mergeable, PullDetail, PullHead, PullState};
use lycoris_state::RepoSnapshot;

use crate::AppState;
use crate::conflicts::{ConflictEditor, has_content};
use crate::github_status::open_web;
use crate::pull_requests::context::remote_repo;
use crate::sync::verb::{name_on_remote, remote_of};

/// What "Resolve conflicts" needs from the pull request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Conflicts {
    /// The pull request's page (`https://github.com/owner/name/pull/7`).
    url: String,
    /// Where its head lives.
    head: PullHead,
}

impl Conflicts {
    /// The pull request's conflicts, when it is open and GitHub says it has some.
    pub(crate) fn of(pull: &PullDetail) -> Option<Conflicts> {
        (pull.state == PullState::Open && has_conflicts(&pull.merge)).then(|| Conflicts {
            url: pull.url.clone(),
            head: pull.head.clone(),
        })
    }
}

/// Whether GitHub reports conflicts with the base.
fn has_conflicts(facts: &MergeFacts) -> bool {
    facts.mergeable == Mergeable::Conflicting || facts.state == MergeStateStatus::Dirty
}

/// Where "Resolve conflicts" goes (module docs).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    /// This conflicted file of the active repository, in the conflict editor.
    Editor(BString),
    /// This page on GitHub.
    Web(String),
}

/// Where "Resolve conflicts" goes for `conflicts`, given the active repository's snapshot.
pub(crate) fn target(snapshot: Option<&RepoSnapshot>, conflicts: &Conflicts) -> Target {
    snapshot
        .filter(|snapshot| checked_out(snapshot, conflicts))
        .and_then(|snapshot| {
            snapshot
                .status
                .entries
                .iter()
                .find(|entry| entry.conflict.is_some_and(has_content))
                .map(|entry| entry.path.clone())
        })
        .map_or_else(
            || Target::Web(format!("{}/conflicts", conflicts.url)),
            Target::Editor,
        )
}

/// Whether the current branch of `snapshot` tracks the pull request's head branch on its
/// head repository.
fn checked_out(snapshot: &RepoSnapshot, conflicts: &Conflicts) -> bool {
    let (Some(head_repo), Some(upstream)) = (&conflicts.head.repo, snapshot.current_upstream())
    else {
        return false;
    };
    let tracking = upstream.name.as_bstr();
    let Some(remote) = remote_of(tracking, &snapshot.remotes) else {
        return false;
    };
    let Some(hosted) = remote_repo(remote) else {
        return false;
    };
    conflicts
        .url
        .starts_with(&format!("https://{}/", hosted.host))
        && hosted.owner.eq_ignore_ascii_case(&head_repo.owner)
        && hosted.name.eq_ignore_ascii_case(&head_repo.name)
        && name_on_remote(tracking, remote) == Some(conflicts.head.branch.as_bytes().as_bstr())
}

/// Runs "Resolve conflicts" (module docs).
pub(crate) fn resolve(conflicts: &Conflicts, cx: &mut App) {
    let snapshot = AppState::global(cx)
        .workspace
        .read(cx)
        .active(cx)
        .and_then(|model| model.read(cx).snapshot().cloned());
    match target(snapshot.as_deref(), conflicts) {
        Target::Editor(path) => {
            ConflictEditor::open(path, cx);
        }
        Target::Web(url) => open_web(&url, cx),
    }
}
