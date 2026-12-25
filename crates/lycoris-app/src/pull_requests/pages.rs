//! "Open on GitHub" for the current branch: its comparison with the base
//! (`branches::CompareOnGitHub`, Ctrl+Shift+C) and its files (`branches::OpenBranchOnGitHub`,
//! Ctrl+Alt+B). Both need the branch published to a repository on a GitHub host.

use gpui::App;
use lycoris_github::{PullState, RepoRef};

use super::context::{github_repo, head_branch};
use super::create::{likely_default, remote_branches};
use super::urls;
use crate::AppState;
use crate::screens::branches::active_model;

/// The current branch's comparison page: with its open pull request's base, else the
/// repository's likely default branch, else whatever GitHub's default is. A branch in a
/// fork compares as `owner:branch` in the repository it would be merged into.
pub(crate) fn compare_page(cx: &App) -> Option<String> {
    let model = active_model(cx)?;
    let snapshot = model.read(cx).snapshot()?;
    let github = github_repo(snapshot)?;
    let head = head_branch(snapshot)?;
    let pushed = head.pushed.as_ref()?;
    let hosted = pushed.repo.as_ref()?;
    let head_ref = if hosted.owner.eq_ignore_ascii_case(&github.repo.owner) {
        pushed.branch.clone()
    } else {
        format!("{}:{}", hosted.owner, pushed.branch)
    };
    let pull_base = AppState::global(cx)
        .sync
        .read(cx)
        .branch()
        .pull
        .as_ref()
        .filter(|pull| pull.state == PullState::Open)
        .map(|pull| pull.base.clone());
    let base = pull_base.or_else(|| likely_default(&remote_branches(snapshot, &github.remote)));
    Some(match base {
        Some(base) => urls::compare(&github.host, &github.repo, &base, &head_ref),
        None => urls::compare_with_default(&github.host, &github.repo, &head_ref),
    })
}

/// The current branch's files on GitHub, in the repository it is pushed to.
pub(crate) fn branch_page(cx: &App) -> Option<String> {
    let model = active_model(cx)?;
    let snapshot = model.read(cx).snapshot()?;
    let head = head_branch(snapshot)?;
    let pushed = head.pushed?;
    let hosted = pushed.repo?;
    let repo = RepoRef::new(hosted.owner, hosted.name);
    Some(urls::tree(&hosted.host, &repo, &pushed.branch))
}
