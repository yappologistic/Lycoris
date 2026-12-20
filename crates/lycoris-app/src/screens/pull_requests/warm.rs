//! Reading the GitHub list screens' cached first pages ahead: the open
//! pull requests, the open issues and the runs on the current branch of the active GitHub
//! repository, [`WARM_DELAY`] after the main window opens (its first frames are drawn by then)
//! and again whenever another GitHub repository becomes active. A screen visited for the first time then starts from that
//! value and draws its rows in its first frame instead of after a cache read
//! ([`lycoris_state::warm_list_scopes`]). Nothing is requested from GitHub.
//!
//! The active repository's model is observed as well as the workspace: a repository just
//! opened has no remotes until its first status lands, and the warm-up follows them then.

use std::time::Duration;

use gpui::{App, AppContext as _, Context, Entity, EntityId, Global, Subscription, Task};
use lycoris_git::RemoteRepo;
use lycoris_github::RunFilter;

use crate::shell::Shell;
use crate::{AppState, active_github_repository};

/// How long after the main window opens the warm-up starts: start-up is done and the first
/// frames are drawn, so the cache reads compete with nothing the user waits for.
pub const WARM_DELAY: Duration = Duration::from_millis(500);

/// Keeps the warm-up alive for the app's lifetime.
struct WarmGlobal(Entity<ListWarmer>);

impl Global for WarmGlobal {}

/// Warms the list screens' scopes of the active GitHub repository. See the module docs.
pub(crate) struct ListWarmer {
    /// The repository last warmed.
    warmed: Option<RemoteRepo>,
    /// The active repository's model, observed for its remotes.
    active_model: Option<(EntityId, Subscription)>,
    task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

/// Starts warming [`WARM_DELAY`] after the main window opens. Needs [`AppState`].
pub(crate) fn init(cx: &mut App) {
    cx.observe_new(|_: &mut Shell, _, cx| {
        cx.spawn(async move |_, cx| {
            cx.background_executor().timer(WARM_DELAY).await;
            cx.update(|cx| {
                if !cx.has_global::<WarmGlobal>() {
                    let warmer = cx.new(ListWarmer::new);
                    cx.set_global(WarmGlobal(warmer));
                }
            });
        })
        .detach();
    })
    .detach();
}

/// The repository whose list scopes were last warmed, if the warm-up has started.
pub fn warmed_repository(cx: &App) -> Option<RemoteRepo> {
    cx.try_global::<WarmGlobal>()
        .and_then(|global| global.0.read(cx).warmed.clone())
}

impl ListWarmer {
    fn new(cx: &mut Context<'_, Self>) -> Self {
        let state = AppState::global(cx);
        let workspace = state.workspace.clone();
        let session = state.session.clone();
        let mut warmer = Self {
            warmed: None,
            active_model: None,
            task: None,
            _subscriptions: vec![
                cx.observe(&workspace, |this, _, cx| this.follow(cx)),
                cx.observe(&session, |this, _, cx| this.follow(cx)),
            ],
        };
        warmer.follow(cx);
        warmer
    }

    /// Warms the active GitHub repository's list scopes unless they were warmed last.
    fn follow(&mut self, cx: &mut Context<'_, Self>) {
        self.observe_active_model(cx);
        let repo = active_github_repository(cx);
        if repo == self.warmed {
            return;
        }
        self.warmed.clone_from(&repo);
        self.task = repo.map(|repo| {
            // The filter the Actions screen opens with: the runs on the current branch.
            let runs = RunFilter {
                branch: crate::screens::actions::current_branch(cx),
                ..RunFilter::default()
            };
            let github = AppState::global(cx).github.clone();
            lycoris_state::warm_list_scopes(&repo, runs, &github, cx)
        });
    }

    /// Observes the active repository's model (once per repository).
    fn observe_active_model(&mut self, cx: &mut Context<'_, Self>) {
        let model = AppState::global(cx).workspace.read(cx).active(cx).cloned();
        let id = model.as_ref().map(Entity::entity_id);
        if self.active_model.as_ref().map(|(observed, _)| *observed) == id {
            return;
        }
        self.active_model = model.map(|model| {
            let observing = cx.observe(&model, |this, _, cx| this.follow(cx));
            (model.entity_id(), observing)
        });
    }
}
