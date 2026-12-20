//! Reading the main window's place from its views, and showing a place again.
//!
//! The shell knows the screen; the Pull requests, Issues and Actions screens know the item
//! they show. Nothing here is called while one of them is being updated (a read of a view
//! that is mid-update would fail): [`current`] runs from deferred work only.

use std::collections::HashSet;

use gpui::{AnyView, App, Entity, EntityId, Subscription, Window};
use lycoris_store::RepoId;

use super::history::{Detail, Location, Selection};
use crate::conversation::Timeline;
use crate::screens::Opening;
use crate::screens::actions::ActionsScreen;
use crate::screens::changes::Changes;
use crate::screens::history::HistoryScreen;
use crate::screens::issues::IssuesScreen;
use crate::screens::pull_requests::{DetailTab, PullRequestsScreen};
use crate::{AppState, Screen};

/// The conversation the main window shows: a pull request's on its Conversation tab, or an
/// issue's. What `Ctrl+F` searches.
pub(super) fn shown_timeline(cx: &App) -> Option<Entity<Timeline>> {
    let shell = AppState::global(cx).shell()?;
    let shell = shell.read(cx);
    let screen = shell.screen();
    let view = shell.screen_view(screen)?;
    match screen {
        Screen::PullRequests => {
            let screen = view.downcast::<PullRequestsScreen>().ok()?;
            let detail = screen.read(cx).detail()?.read(cx);
            (detail.tab() == DetailTab::Conversation).then(|| detail.timeline().clone())
        }
        Screen::Issues => {
            let screen = view.downcast::<IssuesScreen>().ok()?;
            let detail = screen.read(cx).detail()?.read(cx);
            Some(detail.timeline().clone())
        }
        _ => None,
    }
}

/// The repository a location of `screen` belongs to: the active one for a repository
/// screen, none for the others.
pub(super) fn repository_of(screen: Screen, cx: &App) -> Option<RepoId> {
    if !screen.needs_repository() {
        return None;
    }
    let active = AppState::global(cx).workspace.read(cx).active(cx)?;
    Some(active.read(cx).id)
}

/// Where the main window is: the screen, its repository and the item open in it, with the
/// selection only where the place shows it itself (a pull request's tab). `None` without a
/// main window and on the first-run screen, which is not a place to return to.
pub(super) fn current(cx: &App) -> Option<Location> {
    let shell = AppState::global(cx).shell()?;
    let shell = shell.read(cx);
    let screen = shell.screen();
    if screen == Screen::FirstRun {
        return None;
    }
    let view = shell.screen_view(screen);
    let mut selection = None;
    let detail = match screen {
        Screen::PullRequests => view
            .and_then(|view| view.downcast::<PullRequestsScreen>().ok())
            .and_then(|screen| screen.read(cx).detail().cloned())
            .map(|detail| {
                let detail = detail.read(cx);
                selection = Some(Selection::PullTab(detail.tab()));
                Detail::PullRequest {
                    repo: detail.repo().clone(),
                    number: detail.number(),
                }
            }),
        Screen::Issues => view
            .and_then(|view| view.downcast::<IssuesScreen>().ok())
            .and_then(|screen| screen.read(cx).detail().cloned())
            .map(|detail| {
                let detail = detail.read(cx);
                Detail::Issue {
                    repo: detail.repo().clone(),
                    number: detail.number(),
                }
            }),
        Screen::Actions => view
            .and_then(|view| view.downcast::<ActionsScreen>().ok())
            .and_then(|screen| screen.read(cx).detail().cloned())
            .map(|detail| Detail::Run {
                run_id: detail.read(cx).run_id(),
            }),
        _ => None,
    };
    Some(Location {
        screen,
        repo: repository_of(screen, cx),
        detail,
        selection,
    })
}

/// Starts watching the screens that open an item and are built by now but not in `watched`:
/// `changed` runs whenever one of them notifies. Returns each new watch with its screen.
pub(super) fn watch_screens(
    watched: &HashSet<EntityId>,
    cx: &mut App,
    changed: fn(&mut App),
) -> Vec<(AnyView, Subscription)> {
    let Some(shell) = AppState::global(cx).shell() else {
        return Vec::new();
    };
    let views: Vec<_> = [Screen::PullRequests, Screen::Issues, Screen::Actions]
        .into_iter()
        .filter_map(|screen| shell.read(cx).screen_view(screen))
        .filter(|view| !watched.contains(&view.entity_id()))
        .collect();
    views
        .into_iter()
        .filter_map(|view| {
            let watch = if let Ok(screen) = view.clone().downcast::<PullRequestsScreen>() {
                cx.observe(&screen, move |_, cx| changed(cx))
            } else if let Ok(screen) = view.clone().downcast::<IssuesScreen>() {
                cx.observe(&screen, move |_, cx| changed(cx))
            } else {
                let screen = view.clone().downcast::<ActionsScreen>().ok()?;
                cx.observe(&screen, move |_, cx| changed(cx))
            };
            Some((view, watch))
        })
        .collect()
}

/// Shows `target` again: its repository becomes the active one if it is still in the list,
/// its screen shows, the item it had open opens (the one kept from the earlier visit, when
/// the screen still has it) or closes, and its selection is selected. A step that can no
/// longer be made (the screen is unavailable, the commit is gone) leaves the window on
/// whatever it could show.
pub(super) fn show(target: &Location, window: &mut Window, cx: &mut App) {
    let state = AppState::global(cx);
    let Some(shell) = state.shell() else {
        return;
    };
    let workspace = state.workspace.clone();
    if let Some(id) = target.repo
        && repository_of(target.screen, cx) != Some(id)
        && workspace.read(cx).repository(id, cx).is_some()
    {
        workspace.update(cx, |workspace, cx| workspace.activate(id, cx));
    }
    let screen = target.screen;
    let view = shell.update(cx, |shell, cx| {
        shell.navigate(screen, window, cx);
        (shell.screen() == screen)
            .then(|| shell.screen_view(screen))
            .flatten()
    });
    let Some(view) = view else {
        return;
    };
    match screen {
        Screen::PullRequests => {
            let Ok(screen) = view.downcast::<PullRequestsScreen>() else {
                return;
            };
            screen.update(cx, |screen, cx| match &target.detail {
                Some(Detail::PullRequest { repo, number }) => {
                    screen.open_detail(repo.clone(), *number, Opening::Restored, window, cx);
                    if let (Some(detail), Some(Selection::PullTab(tab))) =
                        (screen.detail().cloned(), &target.selection)
                    {
                        detail.update(cx, |detail, cx| detail.show_tab(*tab, window, cx));
                    }
                }
                _ => screen.close_detail(window, cx),
            });
        }
        Screen::Issues => {
            let Ok(screen) = view.downcast::<IssuesScreen>() else {
                return;
            };
            screen.update(cx, |screen, cx| match &target.detail {
                Some(Detail::Issue { repo, number }) => {
                    screen.open_issue(repo.clone(), *number, Opening::Restored, window, cx);
                }
                _ if screen.detail().is_some() => {
                    // Back here means the list, not the screen the issue was opened from.
                    screen.set_origin(Screen::Issues);
                    screen.back(window, cx);
                }
                _ => {}
            });
        }
        Screen::Actions => {
            if let (Ok(screen), Some(Detail::Run { run_id })) =
                (view.downcast::<ActionsScreen>(), &target.detail)
            {
                screen.update(cx, |screen, cx| screen.open_run(*run_id, None, window, cx));
            }
        }
        Screen::History => {
            if let (Ok(screen), Some(Selection::Commit(oid))) =
                (view.downcast::<HistoryScreen>(), &target.selection)
            {
                let oid = *oid;
                screen.update(cx, |screen, cx| screen.select_commit(oid, window, cx));
            }
        }
        Screen::Changes => {
            if let (Ok(screen), Some(Selection::Path { list, path })) =
                (view.downcast::<Changes>(), &target.selection)
            {
                screen.update(cx, |screen, cx| screen.restore_cursor(*list, path, cx));
            }
        }
        _ => {}
    }
}
