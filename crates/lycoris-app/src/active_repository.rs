//! [`ActiveRepository`]: how a repository screen follows the active repository.
//!
//! A screen embeds one with the [`RefreshScope`] it renders (Changes: `STATUS | HEAD |
//! BRANCHES`) and re-derives its view-model in `on_change`, which runs when:
//!
//! - another repository becomes active (or the first one does, once the list has loaded),
//! - the active repository's [`RepoState`] changes (opening, open, missing, untrusted, ...),
//! - a refresh replaced part of the snapshot that intersects the scope.
//!
//! Refreshes of parts the screen does not show are ignored, so a status-only change never
//! rebuilds a history list. `on_change` runs on the UI thread: move expensive derivation to
//! `cx.background_spawn` and keep the task in a field (latest wins).

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{App, Context, Entity, Subscription, Window};
use lycoris_state::{
    RefreshScope, RepoSnapshot, RepoState, RepositoryEvent, RepositoryModel, Workspace,
    WorkspaceEvent,
};

use crate::AppState;

type OnChange<V> = Rc<dyn Fn(&mut V, &mut Window, &mut Context<'_, V>)>;

/// Follows the active repository for a view `V`. Keep it in a field of the view: dropping it
/// stops the callbacks.
pub struct ActiveRepository {
    scope: RefreshScope,
    workspace: Entity<Workspace>,
    /// The subscription to the active repository's events, replaced when another one becomes
    /// active by the workspace subscription (which holds it weakly). Declared first so it
    /// drops first.
    _model_events: Rc<Cell<Option<Subscription>>>,
    _workspace_events: Subscription,
}

impl std::fmt::Debug for ActiveRepository {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActiveRepository")
            .field("scope", &self.scope)
            .finish_non_exhaustive()
    }
}

impl ActiveRepository {
    /// Starts following the active repository of [`AppState::workspace`] for the view `cx`
    /// belongs to, calling `on_change` as described in the module docs. It is not called for
    /// the repository already active now: read the current state when building the view.
    pub fn new<V: 'static>(
        scope: RefreshScope,
        window: &mut Window,
        cx: &mut Context<'_, V>,
        on_change: impl Fn(&mut V, &mut Window, &mut Context<'_, V>) + 'static,
    ) -> ActiveRepository {
        let workspace = AppState::global(cx).workspace.clone();
        let on_change: OnChange<V> = Rc::new(on_change);
        let model_events =
            Rc::new(Cell::new(workspace.read(cx).active(cx).cloned().map(
                |model| follow(&model, scope, on_change.clone(), window, cx),
            )));
        // Weak: dropping the workspace subscription must not drop the model subscription from
        // inside GPUI's subscriber bookkeeping; the field below owns it.
        let slot = Rc::downgrade(&model_events);
        let workspace_events = cx.subscribe_in(
            &workspace,
            window,
            move |view, workspace, event, window, cx| {
                if *event != WorkspaceEvent::ActiveChanged {
                    return;
                }
                let Some(slot) = slot.upgrade() else {
                    return;
                };
                let active = workspace.read(cx).active(cx).cloned();
                slot.set(active.map(|model| follow(&model, scope, on_change.clone(), window, cx)));
                on_change(view, window, cx);
            },
        );
        ActiveRepository {
            scope,
            workspace,
            _model_events: model_events,
            _workspace_events: workspace_events,
        }
    }

    /// The active repository's model, if a repository is active.
    pub fn model<'a>(&self, cx: &'a App) -> Option<&'a Entity<RepositoryModel>> {
        self.workspace.read(cx).active(cx)
    }

    /// The active repository's latest snapshot, while it is open.
    pub fn snapshot(&self, cx: &App) -> Option<Arc<RepoSnapshot>> {
        self.model(cx)?.read(cx).snapshot().cloned()
    }

    /// Where the active repository is in its life, if one is active.
    pub fn state(&self, cx: &App) -> Option<RepoState> {
        Some(self.model(cx)?.read(cx).state().clone())
    }
}

/// Subscribes the view to `model`'s events, calling `on_change` for state changes and for
/// refreshes that intersect `scope`.
fn follow<V: 'static>(
    model: &Entity<RepositoryModel>,
    scope: RefreshScope,
    on_change: OnChange<V>,
    window: &mut Window,
    cx: &mut Context<'_, V>,
) -> Subscription {
    cx.subscribe_in(model, window, move |view, _, event, window, cx| {
        let relevant = match event {
            RepositoryEvent::StateChanged => true,
            RepositoryEvent::SnapshotChanged(changed) => changed.intersects(scope),
            RepositoryEvent::WatchLimited => false,
        };
        if relevant {
            on_change(view, window, cx);
        }
    })
}
