//! The repository's labels, open milestones and teams, which the label, milestone and
//! reviewer pickers offer: read from GitHub the first time a picker opens for a repository
//! and kept for the rest of the run (they change rarely; F5 in a picker reads labels and
//! milestones again).

use std::collections::HashMap;

use gpui::{App, AppContext as _, Global, Task};
use lycoris_git::RemoteRepo;
use lycoris_github::{Label, Milestone, RepoRef, TeamSummary};

use crate::AppState;

/// What is known about one repository's labels or milestones.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Loaded<T> {
    /// Nothing asked yet.
    #[default]
    Unknown,
    /// Being read.
    Loading,
    /// GitHub's answer.
    Ready(Vec<T>),
    /// The read failed, in plain words.
    Failed(String),
}

#[derive(Default)]
struct Entry {
    labels: Loaded<Label>,
    milestones: Loaded<Milestone>,
    teams: Loaded<TeamSummary>,
    labels_task: Option<Task<()>>,
    milestones_task: Option<Task<()>>,
    teams_task: Option<Task<()>>,
}

/// The app-wide cache, keyed by repository.
#[derive(Default)]
struct RepoMeta {
    entries: HashMap<RemoteRepo, Entry>,
}

impl Global for RepoMeta {}

/// `repo`'s labels as far as they are known.
pub(crate) fn labels(repo: &RemoteRepo, cx: &App) -> Loaded<Label> {
    cx.try_global::<RepoMeta>()
        .and_then(|meta| meta.entries.get(repo))
        .map_or(Loaded::Unknown, |entry| entry.labels.clone())
}

/// `repo`'s open milestones as far as they are known.
pub(crate) fn milestones(repo: &RemoteRepo, cx: &App) -> Loaded<Milestone> {
    cx.try_global::<RepoMeta>()
        .and_then(|meta| meta.entries.get(repo))
        .map_or(Loaded::Unknown, |entry| entry.milestones.clone())
}

/// Reads `repo`'s labels unless they are known or being read (or always, with `again`).
/// Windows redraw when the answer lands.
pub(crate) fn load_labels(repo: &RemoteRepo, again: bool, cx: &mut App) {
    let current = labels(repo, cx);
    if !again && !matches!(current, Loaded::Unknown | Loaded::Failed(_)) {
        return;
    }
    let Some(client) = client(repo, cx) else {
        set(cx, repo, |entry| {
            entry.labels = Loaded::Failed("Sign in to GitHub to see labels.".to_owned());
        });
        return;
    };
    set(cx, repo, |entry| entry.labels = Loaded::Loading);
    let repo_ref = RepoRef::new(&repo.owner, &repo.name);
    let fetch = cx.background_spawn(async move { client.labels(&repo_ref).await });
    let key = repo.clone();
    let task = cx.spawn(async move |cx| {
        let answer = fetch.await;
        cx.update(|cx| {
            set(cx, &key, |entry| {
                entry.labels = match answer {
                    Ok(labels) => Loaded::Ready(labels),
                    Err(error) => Loaded::Failed(format!("Couldn't load labels: {error}")),
                };
            });
            cx.refresh_windows();
        });
    });
    set(cx, repo, |entry| entry.labels_task = Some(task));
}

/// Reads `repo`'s open milestones unless they are known or being read (or always, with
/// `again`). Windows redraw when the answer lands.
pub(crate) fn load_milestones(repo: &RemoteRepo, again: bool, cx: &mut App) {
    let current = milestones(repo, cx);
    if !again && !matches!(current, Loaded::Unknown | Loaded::Failed(_)) {
        return;
    }
    let Some(client) = client(repo, cx) else {
        set(cx, repo, |entry| {
            entry.milestones = Loaded::Failed("Sign in to GitHub to see milestones.".to_owned());
        });
        return;
    };
    set(cx, repo, |entry| entry.milestones = Loaded::Loading);
    let repo_ref = RepoRef::new(&repo.owner, &repo.name);
    let fetch = cx.background_spawn(async move { client.milestones(&repo_ref).await });
    let key = repo.clone();
    let task = cx.spawn(async move |cx| {
        let answer = fetch.await;
        cx.update(|cx| {
            set(cx, &key, |entry| {
                entry.milestones = match answer {
                    Ok(milestones) => Loaded::Ready(milestones),
                    Err(error) => Loaded::Failed(format!("Couldn't load milestones: {error}")),
                };
            });
            cx.refresh_windows();
        });
    });
    set(cx, repo, |entry| entry.milestones_task = Some(task));
}

/// `repo`'s teams that can be asked to review, as far as they are known.
pub(crate) fn teams(repo: &RemoteRepo, cx: &App) -> Loaded<TeamSummary> {
    cx.try_global::<RepoMeta>()
        .and_then(|meta| meta.entries.get(repo))
        .map_or(Loaded::Unknown, |entry| entry.teams.clone())
}

/// Reads `repo`'s teams unless they are known or being read. Windows redraw when the answer
/// lands. Without anyone signed in there are none to offer.
pub(crate) fn load_teams(repo: &RemoteRepo, cx: &mut App) {
    if !matches!(teams(repo, cx), Loaded::Unknown | Loaded::Failed(_)) {
        return;
    }
    let Some(client) = client(repo, cx) else {
        set(cx, repo, |entry| entry.teams = Loaded::Ready(Vec::new()));
        return;
    };
    set(cx, repo, |entry| entry.teams = Loaded::Loading);
    let repo_ref = RepoRef::new(&repo.owner, &repo.name);
    let fetch = cx.background_spawn(async move { client.reviewer_teams(&repo_ref).await });
    let key = repo.clone();
    let task = cx.spawn(async move |cx| {
        let answer = fetch.await;
        cx.update(|cx| {
            set(cx, &key, |entry| {
                entry.teams = match answer {
                    Ok(teams) => Loaded::Ready(teams),
                    Err(error) => Loaded::Failed(format!("Couldn't load teams: {error}")),
                };
            });
            cx.refresh_windows();
        });
    });
    set(cx, repo, |entry| entry.teams_task = Some(task));
}

/// The API client of `repo`'s host, when someone is signed in to it.
fn client(repo: &RemoteRepo, cx: &App) -> Option<lycoris_github::Client> {
    cx.try_global::<AppState>()?
        .session
        .read(cx)
        .client_for_repo(repo)
}

fn set(cx: &mut App, repo: &RemoteRepo, change: impl FnOnce(&mut Entry)) {
    let meta = cx.default_global::<RepoMeta>();
    change(meta.entries.entry(repo.clone()).or_default());
}
