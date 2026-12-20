//! The Actions row's sidebar count: how many workflows' newest run on the
//! current branch failed (cancelled runs do not count), with a danger dot.
//!
//! The count comes from the runs list's first page for the current branch: the same scope
//! as the screen's default view, watched through the app's one [`RunLists`], so the badge
//! and the list share a single poller. One idle refresh interval ([`RUN_LIST_IDLE_POLL`])
//! after the badge starts following a branch, it shows its watch, so the count revalidates in
//! the background at the list's cadence (the scheduler pauses it while the window is hidden)
//! and a failing run is flagged without the screen ever being opened. The wait leaves the
//! requests of opening a repository to what is on screen; while the screen shows the same
//! filter, the poll costs nothing extra.
//!
//! The badge follows the active repository's model as well as the workspace, so switching
//! branches (here or in a terminal) moves it to the new branch's runs; a refresh that changes
//! neither the repository nor the branch costs a comparison.

use gpui::{App, AppContext as _, Context, Entity, EntityId, Global, Subscription, Task};
use lycoris_git::{Head, RemoteRepo};
use lycoris_github::{RunFilter, RunState};
use lycoris_state::{RUN_LIST_IDLE_POLL, RunListScope, RunListWatch, RunLists, ScopeEvent};

use crate::screens::SidebarBadge;
use crate::shell::Shell;
use crate::{AppState, active_github_repository};

/// The active repository's current branch, if it is on one.
pub(crate) fn current_branch(cx: &App) -> Option<String> {
    let model = AppState::global(cx).workspace.read(cx).active(cx)?;
    match &model.read(cx).snapshot()?.head {
        Head::Branch { name, .. } | Head::Unborn { name } => Some(name.to_string()),
        Head::Detached { .. } => None,
    }
}

/// Follows the current branch's runs.
pub(crate) struct RunsBadge {
    origin: Option<(RemoteRepo, Option<String>)>,
    /// The watch of the runs, with the subscription that redraws the sidebar when they
    /// change and the timer that shows the watch.
    watch: Option<(Entity<RunListWatch>, Subscription, Task<()>)>,
    /// The active repository's model, observed for its branch and remotes.
    active_model: Option<(EntityId, Subscription)>,
    _subscriptions: [Subscription; 2],
}

impl std::fmt::Debug for RunsBadge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunsBadge")
            .field("origin", &self.origin)
            .finish_non_exhaustive()
    }
}

struct GlobalBadge(Entity<RunsBadge>);

impl Global for GlobalBadge {}

/// The app's one [`RunLists`]: every runs list (the badge's, the screen's) is a watch of it.
struct GlobalRunLists(Entity<RunLists>);

impl Global for GlobalRunLists {}

/// A watch of `scope`'s runs, sharing its poller with every other watch of the same
/// repository and filter. It starts hidden. Needs [`AppState`].
pub(crate) fn watch(scope: RunListScope, cx: &mut App) -> Entity<RunListWatch> {
    let lists = if let Some(global) = cx.try_global::<GlobalRunLists>() {
        global.0.clone()
    } else {
        let context = AppState::global(cx).github.clone();
        let lists = cx.new(|_| RunLists::new(context));
        cx.set_global(GlobalRunLists(lists.clone()));
        lists
    };
    lists.update(cx, |lists, cx| lists.watch(scope, cx))
}

/// Starts following the current branch's runs. Needs [`AppState`].
pub(crate) fn init(cx: &mut App) {
    let badge = cx.new(|cx| {
        let state = AppState::global(cx);
        let workspace = state.workspace.clone();
        let session = state.session.clone();
        let mut badge = RunsBadge {
            origin: None,
            watch: None,
            active_model: None,
            _subscriptions: [
                cx.observe(&workspace, |badge: &mut RunsBadge, _, cx| badge.follow(cx)),
                cx.observe(&session, |badge: &mut RunsBadge, _, cx| badge.follow(cx)),
            ],
        };
        badge.follow(cx);
        badge
    });
    cx.set_global(GlobalBadge(badge));
}

/// The sidebar badge: the number of workflows whose newest run on the current branch failed,
/// as last known; `None` (no badge) before anything is known.
pub(crate) fn sidebar_badge(cx: &App) -> Option<SidebarBadge> {
    let badge = cx.try_global::<GlobalBadge>()?.0.read(cx);
    let (watch, _, _) = badge.watch.as_ref()?;
    let failing = watch
        .read(cx)
        .sync()
        .read(cx)
        .value()?
        .latest_per_workflow()
        .into_iter()
        .filter(|run| run.state == RunState::Failure)
        .count();
    Some(SidebarBadge {
        count: failing,
        alert: failing > 0,
    })
}

impl RunsBadge {
    fn follow(&mut self, cx: &mut Context<'_, Self>) {
        self.observe_active_model(cx);
        let origin = active_github_repository(cx).map(|repo| (repo, current_branch(cx)));
        if origin == self.origin {
            return;
        }
        self.origin.clone_from(&origin);
        self.watch = origin.map(|(repo, branch)| {
            let scope = RunListScope {
                repo,
                filter: RunFilter {
                    branch,
                    ..RunFilter::default()
                },
            };
            let watch = watch(scope, cx);
            let sync = watch.read(cx).sync().clone();
            let subscription = cx.subscribe(&sync, |_, _, event, cx| {
                if *event == ScopeEvent::Changed {
                    redraw_sidebar(cx);
                }
            });
            // Shown, after the wait, for as long as the badge follows this branch (see the
            // module docs). Following another branch drops the timer and the watch.
            let shown = watch.downgrade();
            let reveal = cx.spawn(async move |_, cx| {
                cx.background_executor().timer(RUN_LIST_IDLE_POLL).await;
                shown.update(cx, |watch, cx| watch.set_shown(true, cx)).ok();
            });
            (watch, subscription, reveal)
        });
        redraw_sidebar(cx);
    }

    /// Observes the active repository's model (once per repository): its snapshot carries
    /// the remotes and HEAD, which `Workspace` does not notify about.
    fn observe_active_model(&mut self, cx: &mut Context<'_, Self>) {
        let model = AppState::global(cx).workspace.read(cx).active(cx).cloned();
        let id = model.as_ref().map(Entity::entity_id);
        if self.active_model.as_ref().map(|(observed, _)| *observed) == id {
            return;
        }
        self.active_model = model.map(|model| {
            let observing = cx.observe(&model, |badge: &mut RunsBadge, _, cx| badge.follow(cx));
            (model.entity_id(), observing)
        });
    }
}

/// The sidebar reads the count while it draws; asks the shell to draw again if it changed
/// (an idle poll that changes no count draws nothing). Deferred: the shell reads every
/// badge, this one included, which may be mid-update here.
fn redraw_sidebar(cx: &mut App) {
    cx.defer(|cx| {
        if let Some(shell) = AppState::global(cx).shell() {
            shell.update(cx, Shell::badges_changed);
        }
    });
}
