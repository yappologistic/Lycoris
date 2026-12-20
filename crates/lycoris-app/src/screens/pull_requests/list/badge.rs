//! The Pull requests row's sidebar count: open pull requests waiting for my review
//! in the active repository, the "Needs my review" tab's first page.
//!
//! The count comes from that tab's cached search at once and is revalidated while the Pull
//! requests screen is current, with the list's cadence; elsewhere it shows the last answer,
//! so other screens never spend search requests on it.
//!
//! The badge follows the active repository's model as well as the workspace: the remotes
//! come from the model's snapshot, which `Workspace` does not notify about.
//!
//! It counts in the repository the list shows ([`follow_list`]): for a fork, the parent by
//! default, the fork when the list's switch says so. While the list has not yet
//! learned whether the repository is a fork, the badge shows nothing and asks nothing, so it
//! never counts the fork's review requests beside the parent's list. Before the Pull requests
//! screen was ever built, it counts in the active repository's own GitHub repository.

use gpui::{App, AppContext as _, Context, Entity, EntityId, Global, Subscription};
use lycoris_git::RemoteRepo;
use lycoris_state::{PullListScope, PullTab, ScopeEvent, ScopeSync};

use crate::shell::Shell;
use crate::{AppState, active_github_repository};

/// Follows the active repository's review requests.
pub(crate) struct ReviewBadge {
    /// The repository counted in, `None` when there is none (or not known yet).
    origin: Option<RemoteRepo>,
    /// What the list told ([`follow_list`]): the active repository's GitHub repository, and
    /// the one the list shows for it (`None` while it is still asking).
    listed: Option<(RemoteRepo, Option<RemoteRepo>)>,
    /// The tab's scope, with the subscription that redraws the sidebar when it changes.
    sync: Option<(Entity<ScopeSync<PullListScope>>, Subscription)>,
    shown: bool,
    /// The active repository's model, observed for its remotes.
    active_model: Option<(EntityId, Subscription)>,
    _subscriptions: [Subscription; 2],
}

impl std::fmt::Debug for ReviewBadge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReviewBadge")
            .field("origin", &self.origin)
            .finish_non_exhaustive()
    }
}

struct GlobalBadge(Entity<ReviewBadge>);

impl Global for GlobalBadge {}

/// Starts following the active repository's review requests. Needs [`AppState`].
pub(crate) fn init(cx: &mut App) {
    let badge = cx.new(|cx| {
        let state = AppState::global(cx);
        let workspace = state.workspace.clone();
        let session = state.session.clone();
        let mut badge = ReviewBadge {
            origin: None,
            listed: None,
            sync: None,
            shown: false,
            active_model: None,
            _subscriptions: [
                cx.observe(&workspace, |badge: &mut ReviewBadge, _, cx| {
                    badge.follow(cx);
                }),
                cx.observe(&session, |badge: &mut ReviewBadge, _, cx| {
                    badge.follow(cx);
                }),
            ],
        };
        badge.follow(cx);
        badge
    });
    cx.set_global(GlobalBadge(badge));
}

/// How many open pull requests wait for my review in the active repository, as last known.
pub(crate) fn count(cx: &App) -> Option<usize> {
    let badge = cx.try_global::<GlobalBadge>()?.0.read(cx);
    let (sync, _) = badge.sync.as_ref()?;
    let list = sync.read(cx).value()?;
    let shown = list.rows.len();
    Some(
        list.total
            .map_or(shown, |total| usize::try_from(total).unwrap_or(usize::MAX)),
    )
}

/// The Pull requests list follows `origin` (the active repository's GitHub repository) and
/// shows `shows`: the same, the fork's parent, or `None` while it is still asking GitHub.
pub(crate) fn follow_list(origin: Option<RemoteRepo>, shows: Option<RemoteRepo>, cx: &mut App) {
    if let Some(badge) = cx
        .try_global::<GlobalBadge>()
        .map(|global| global.0.clone())
    {
        badge.update(cx, |badge, cx| {
            badge.listed = origin.map(|origin| (origin, shows));
            badge.follow(cx);
        });
    }
}

/// The Pull requests screen became current (`true`) or stopped being current.
pub(crate) fn set_shown(shown: bool, cx: &mut App) {
    if let Some(badge) = cx
        .try_global::<GlobalBadge>()
        .map(|global| global.0.clone())
    {
        badge.update(cx, |badge, cx| badge.set_shown(shown, cx));
    }
}

impl ReviewBadge {
    fn follow(&mut self, cx: &mut Context<'_, Self>) {
        self.observe_active_model(cx);
        let active = active_github_repository(cx);
        let origin = match &self.listed {
            // Once the list exists it says which repository it shows; until it has followed a
            // newly active repository (its observer may run after this one), count nothing.
            Some((listed, shows)) if active.as_ref() == Some(listed) => shows.clone(),
            Some(_) => None,
            None => active,
        };
        if origin == self.origin {
            return;
        }
        self.origin.clone_from(&origin);
        self.sync = origin.map(|repo| {
            let context = AppState::global(cx).github.clone();
            let shown = self.shown;
            let sync = cx.new(|cx| {
                let mut sync = ScopeSync::new(
                    PullListScope::new(repo, PullTab::NeedsMyReview, ""),
                    context,
                    cx,
                );
                sync.set_shown(shown, cx);
                sync
            });
            let subscription = cx.subscribe(&sync, |_, _, event, cx| {
                if *event == ScopeEvent::Changed {
                    redraw_sidebar(cx);
                }
            });
            (sync, subscription)
        });
        redraw_sidebar(cx);
    }

    fn set_shown(&mut self, shown: bool, cx: &mut Context<'_, Self>) {
        self.shown = shown;
        if let Some((sync, _)) = &self.sync {
            sync.update(cx, |sync, cx| sync.set_shown(shown, cx));
        }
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
            let observing = cx.observe(&model, |badge: &mut ReviewBadge, _, cx| badge.follow(cx));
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
