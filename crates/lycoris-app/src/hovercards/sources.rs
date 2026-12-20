//! What the screens already hold about an item: the rows of the Pull requests and Issues
//! lists, and the pull request or issue open in each. Read from memory on the UI thread;
//! nothing here asks GitHub or a database.

use gpui::App;
use lycoris_git::RemoteRepo;
use lycoris_github::{ItemCard, ItemKind, RepoRef};

use crate::screens::issues::IssuesScreen;
use crate::screens::pull_requests::PullRequestsScreen;
use crate::{AppState, Screen};

/// Whether `held` is `repo` (GitHub compares owners and names without case).
fn same_repo(held: &RemoteRepo, repo: &RemoteRepo) -> bool {
    held.host == repo.host
        && held.owner.eq_ignore_ascii_case(&repo.owner)
        && held.name.eq_ignore_ascii_case(&repo.name)
}

/// Item `number` of `repo` as a screen that was visited holds it, if one does.
pub(super) fn item(repo: &RemoteRepo, number: u64, cx: &App) -> Option<ItemCard> {
    let shell = AppState::global(cx).shell()?;
    let shell = shell.read(cx);
    let pulls = shell
        .screen_view(Screen::PullRequests)
        .and_then(|view| view.downcast::<PullRequestsScreen>().ok());
    let issues = shell
        .screen_view(Screen::Issues)
        .and_then(|view| view.downcast::<IssuesScreen>().ok());
    pulls
        .and_then(|screen| pull(screen.read(cx), repo, number, cx))
        .or_else(|| issues.and_then(|screen| issue(screen.read(cx), repo, number, cx)))
}

/// The pull request from the list's rows, else from the detail shown.
fn pull(screen: &PullRequestsScreen, repo: &RemoteRepo, number: u64, cx: &App) -> Option<ItemCard> {
    let row = screen
        .list()
        .read(cx)
        .row_of(repo, number, cx)
        .or_else(|| {
            let detail = screen.detail()?.read(cx);
            (same_repo(detail.repo(), repo) && detail.number() == number)
                .then(|| detail.seed())
                .flatten()
        })?;
    Some(ItemCard {
        repo: row.repo.clone(),
        number,
        title: row.title.clone(),
        kind: ItemKind::PullRequest {
            state: row.state,
            draft: row.draft,
        },
        author: row.author.clone(),
    })
}

/// The issue from the list's rows, else from the detail shown.
fn issue(screen: &IssuesScreen, repo: &RemoteRepo, number: u64, cx: &App) -> Option<ItemCard> {
    let listed = screen
        .list()
        .map(|list| list.read(cx))
        .filter(|list| same_repo(list.repo(), repo))
        .and_then(|list| list.find(number, cx));
    let summary = listed.or_else(|| {
        let detail = screen.detail()?.read(cx);
        (same_repo(detail.repo(), repo) && detail.number() == number)
            .then(|| detail.detail(cx).map(|detail| detail.summary.clone()))
            .flatten()
    })?;
    Some(ItemCard {
        repo: RepoRef::new(repo.owner.clone(), repo.name.clone()),
        number,
        title: summary.title,
        kind: ItemKind::Issue(summary.state),
        author: summary.author,
    })
}
