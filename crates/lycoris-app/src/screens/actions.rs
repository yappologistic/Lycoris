//! The Actions screen: the active repository's workflow runs on the
//! left (420 wide) and the selected run's detail on the right.
//!
//! - `list.rs` (`RunListView`): the filters, the "Show all runs" toggle and the virtualized
//!   two-line rows, with every state of the list.
//! - `detail.rs` (`RunDetailView`): the header and its controls, annotations, jobs,
//!   artifacts and the selected job's steps and log in the log viewer.
//! - `rerun.rs` (`RerunDialog`): the debug-logging question before a re-run.
//! - `dispatch.rs` (`DispatchDialog`): the "Run workflow" form.
//! - `artifacts.rs` (`ArtifactsPanel`): the run's artifacts and their downloads.
//! - `deployments.rs` (`DeploymentsPanel`): environments waiting for review.
//! - `attempts.rs`: the attempt picker of a run that was re-run.
//! - `badge.rs`: the sidebar count of failing workflows on the current branch.
//! - `access.rs`: whether the account may write to the repository (run controls).
//!
//! The list starts on the current branch with the newest run of each workflow, and the
//! detail shows its first row until another is opened (click or Enter).
//!
//! # Keys
//!
//! Ctrl+5 shows the screen (`Workspace`). In the list (`RunList`) Enter opens the selected
//! run and `/` or Ctrl+F go to the Branch filter; in a log (`LogView`) Ctrl+F finds and
//! Ctrl+E jumps to the next error.
//!
//! [`OpenRun`] opens any run (and a job's log) from other features: the pull request checks
//! tab, the checks view and the Inbox.
//!
//! # A run of another repository
//!
//! The list is the active repository's; the detail shows any run on a host an account is
//! signed in to (a notification's run in the Inbox, mostly). Such a detail names its
//! repository in its header, polls like any other while it shows, and refreshes no list.
//! Back and Forward find it again by its run id, which GitHub never reuses on a host.

mod access;
pub(crate) mod artifacts;
mod attempts;
mod badge;
mod commands;
mod deployments;
mod detail;
mod dispatch;
mod list;
mod rerun;

use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    App, AppContext as _, Context, Entity, EntityId, FocusHandle, Focusable, Global,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _, Subscription,
    WeakEntity, Window, div,
};
use lycoris_git::RemoteRepo;
use lycoris_github::RunState;
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{EmptyState, Placeholder};

use crate::commands::{Availability, Category, Command, CommandRegistry};
use crate::navigation::in_main_window;
use crate::panes::{self, Pane};
use crate::screens::SidebarBadge;
use crate::shell::{Refresh, ScreenStatus};
use crate::{AppState, Screen, active_github_repository};
pub(crate) use access::repo_access;
pub(crate) use badge::current_branch;
pub use commands::{
    Actions, ApproveRun, CancelRun, CopyRunLink, Filter, ForceCancelRun, Open, OpenOnGitHub,
    OpenRun, RerunAll, RerunFailed, RunWorkflow, ToggleAllRuns,
};
pub use detail::{FORCE_CANCEL_AFTER, RunDetailView};
pub use dispatch::DispatchDialog;
pub use list::{DISPATCH_REFRESH_AFTER, RunListEvent, RunListView};
pub use rerun::{RerunDialog, RerunTarget};

/// The sidebar row's count: failing workflows on the current branch.
pub(crate) fn sidebar_badge(cx: &App) -> Option<SidebarBadge> {
    badge::sidebar_badge(cx)
}

/// Registers the screen's actions, palette commands and the sidebar count.
pub(crate) fn init(cx: &mut App) {
    badge::init(cx);
    cx.on_action(|_: &Actions, cx| {
        crate::navigate(Screen::Actions, cx);
    });
    cx.on_action(|action: &OpenRun, cx| {
        let action = action.clone();
        let active = active_github_repository(cx);
        let session = AppState::global(cx).session.read(cx);
        let signed_in = session.account_for_host(&action.repo.host).is_some();
        let shown_here = match &active {
            // The screen's own repository shows its states itself, signed in or not.
            Some(active) => *active == action.repo || signed_in,
            // No Actions screen without a GitHub repository.
            None => false,
        };
        if !shown_here {
            crate::github_status::open_web(&action.url(), cx);
            return;
        }
        with_screen(cx, move |screen, window, cx| {
            screen.open_run_of(action.repo, action.run_id, action.job_id, window, cx);
        });
    });
    cx.on_action(|_: &RunWorkflow, cx| {
        with_screen(cx, |screen, window, cx| {
            // The form starts on the shown run's workflow, when that run is the list's.
            let shown = screen.detail.as_ref().and_then(|detail| {
                let detail = detail.read(cx);
                (Some(detail.repo()) == screen.repo.as_ref())
                    .then(|| detail.detail(cx).map(|detail| detail.run.workflow_id))
                    .flatten()
            });
            if let Some(list) = screen.list.clone() {
                list.update(cx, |list, cx| list.run_workflow(shown, window, cx));
            }
        });
    });
    cx.on_action(|_: &ForceCancelRun, cx| {
        with_detail(cx, RunDetailView::ask_force_cancel);
    });
    cx.on_action(|_: &RerunFailed, cx| {
        with_detail(cx, RunDetailView::rerun_failed);
    });
    cx.on_action(|_: &RerunAll, cx| {
        with_detail(cx, RunDetailView::rerun_all);
    });
    cx.on_action(|_: &CancelRun, cx| {
        with_detail(cx, |detail, _, cx| detail.cancel(cx));
    });
    cx.on_action(|_: &ApproveRun, cx| {
        with_detail(cx, |detail, _, cx| detail.approve(cx));
    });
    cx.on_action(|_: &OpenOnGitHub, cx| {
        with_detail(cx, |detail, _, cx| detail.open_on_github(cx));
    });
    cx.on_action(|_: &CopyRunLink, cx| {
        with_detail(cx, |detail, _, cx| detail.copy_link(cx));
    });

    let has_github = Availability::When(Rc::new(|_, cx| active_github_repository(cx).is_some()));
    let when_run = |test: fn(RunState, bool, bool) -> bool| {
        Availability::When(Rc::new(move |_, cx| {
            shown_run(cx).is_some_and(|(state, running, failed)| test(state, running, failed))
        }))
    };
    let commands = [
        Command::new(Actions, "Show workflow runs", Category::Actions)
            .synonyms(&["actions", "ci", "workflows", "builds"])
            .available(has_github),
        Command::new(Open, "Open selected run", Category::Actions).available(Availability::InFocus),
        Command::new(Filter, "Filter workflow runs", Category::Actions)
            .synonyms(&["search runs"])
            .available(Availability::InFocus),
        Command::new(ToggleAllRuns, "Show all runs", Category::Actions)
            .synonyms(&["latest runs", "every run"])
            .available(Availability::InFocus),
        Command::new(RerunFailed, "Re-run failed jobs…", Category::Actions)
            .synonyms(&["retry", "rerun"])
            .available(when_run(|_, running, failed| failed && !running)),
        Command::new(RerunAll, "Re-run all jobs…", Category::Actions)
            .synonyms(&["retry", "rerun"])
            .available(when_run(|state, running, _| {
                !running && state != RunState::ActionRequired
            })),
        Command::new(CancelRun, "Cancel run", Category::Actions)
            .synonyms(&["stop"])
            .available(when_run(|_, running, _| running)),
        Command::new(ApproveRun, "Approve and run", Category::Actions)
            .synonyms(&["approve workflow"])
            .available(when_run(|state, _, _| state == RunState::ActionRequired)),
        Command::new(OpenOnGitHub, "Open run on GitHub", Category::Actions)
            .synonyms(&["browser", "web"])
            .available(when_run(|_, _, _| true)),
        Command::new(CopyRunLink, "Copy run link", Category::Actions)
            .synonyms(&["url", "share"])
            .available(when_run(|_, _, _| true)),
        Command::new(RunWorkflow, "Run workflow…", Category::Actions)
            .synonyms(&["dispatch", "start workflow", "trigger", "workflow_dispatch"])
            .available(Availability::When(Rc::new(|_, cx| {
                active_github_repository(cx).is_some()
            }))),
        Command::new(ForceCancelRun, "Force cancel run…", Category::Actions)
            .synonyms(&["stop", "kill"])
            .available(Availability::When(Rc::new(|_, cx| {
                current_screen(cx)
                    .and_then(|screen| screen.read(cx).detail.clone())
                    .is_some_and(|detail| detail.read(cx).offers_force_cancel())
            }))),
    ];
    for command in commands {
        CommandRegistry::register(command, cx);
    }
}

/// What the status bar shows while the screen is current.
pub(crate) fn status() -> ScreenStatus {
    ScreenStatus::new()
        .hint(Open, "Open")
        .hint(Filter, "Filter")
}

/// The main window's Actions screen, once built. Availability checks run while the palette
/// updates the shell, so they reach the screen through this instead of reading the shell.
struct GlobalScreen(WeakEntity<ActionsScreen>);

impl Global for GlobalScreen {}

/// The Actions screen's view while it is current (shown).
fn current_screen(cx: &App) -> Option<Entity<ActionsScreen>> {
    let screen = cx.try_global::<GlobalScreen>()?.0.upgrade()?;
    screen.read(cx).shown.then_some(screen)
}

/// The shown run's state, whether it runs and whether something failed, while the screen is
/// current and a run is loaded: of its latest attempt, which the run controls act on.
fn shown_run(cx: &App) -> Option<(RunState, bool, bool)> {
    let screen = current_screen(cx)?;
    let detail = screen.read(cx).detail.as_ref()?.read(cx).latest(cx)?;
    Some((detail.run.state, detail.is_running(), detail.has_failures()))
}

/// Navigates to the Actions screen and runs `f` on it there, once the current update ends.
/// Nothing happens while the screen is unavailable (no active GitHub repository).
fn with_screen(
    cx: &mut App,
    f: impl FnOnce(&mut ActionsScreen, &mut Window, &mut Context<'_, ActionsScreen>) + 'static,
) {
    in_main_window(cx, move |window, cx| {
        let Some(shell) = AppState::global(cx).shell() else {
            return;
        };
        let screen = shell.update(cx, |shell, cx| {
            shell.navigate(Screen::Actions, window, cx);
            (shell.screen() == Screen::Actions)
                .then(|| shell.screen_view(Screen::Actions))
                .flatten()
        });
        if let Some(screen) = screen.and_then(|view| view.downcast::<ActionsScreen>().ok()) {
            screen.update(cx, |screen, cx| f(screen, window, cx));
        }
    });
}

/// Runs `f` on the shown run's detail, while the screen is current.
fn with_detail(
    cx: &mut App,
    f: impl FnOnce(&mut RunDetailView, &mut Window, &mut Context<'_, RunDetailView>) + 'static,
) {
    let Some(detail) = current_screen(cx).and_then(|screen| screen.read(cx).detail.clone()) else {
        return;
    };
    in_main_window(cx, move |window, cx| {
        detail.update(cx, |detail, cx| f(detail, window, cx));
    });
}

/// The Actions screen.
pub struct ActionsScreen {
    /// The list's focus handle, kept across repositories: the shell focuses it when the
    /// screen is shown.
    list_focus: FocusHandle,
    /// The GitHub repository the list follows (the active repository's).
    repo: Option<RemoteRepo>,
    list: Option<Entity<RunListView>>,
    detail: Option<Entity<RunDetailView>>,
    /// The runs of other repositories opened here, by run id (see the module docs).
    elsewhere: HashMap<u64, RemoteRepo>,
    shown: bool,
    /// The active repository's model, observed so the screen follows its remotes when they
    /// arrive after the switch (a repository just opened has none yet).
    active_model: Option<(EntityId, Subscription)>,
    _list_subscriptions: Vec<Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl std::fmt::Debug for ActionsScreen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActionsScreen")
            .field("repo", &self.repo)
            .field("detail", &self.detail.is_some())
            .finish_non_exhaustive()
    }
}

impl ActionsScreen {
    /// Creates the screen for the main window, following the active repository.
    pub fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let state = AppState::global(cx);
        let workspace = state.workspace.clone();
        let session = state.session.clone();
        let shell = state.shell();
        let mut subscriptions = vec![
            cx.observe_in(&workspace, window, |this, _, window, cx| {
                this.follow_repository(window, cx);
            }),
            cx.observe_in(&session, window, |this, _, window, cx| {
                this.follow_repository(window, cx);
            }),
        ];
        if let Some(shell) = shell {
            subscriptions.push(cx.observe(&shell, |this, shell, cx| {
                let shown = shell.read(cx).screen() == Screen::Actions;
                this.set_shown(shown, cx);
            }));
        }
        let this = cx.entity().downgrade();
        cx.set_global(GlobalScreen(this));
        panes::register(cx, |screen: &Self, cx| screen.panes(cx));
        let mut screen = Self {
            list_focus: cx.focus_handle(),
            repo: None,
            list: None,
            detail: None,
            elsewhere: HashMap::new(),
            shown: false,
            active_model: None,
            _list_subscriptions: Vec::new(),
            _subscriptions: subscriptions,
        };
        screen.follow_repository(window, cx);
        screen
    }

    /// The runs list, while the active repository has a GitHub remote.
    pub fn list(&self) -> Option<&Entity<RunListView>> {
        self.list.as_ref()
    }

    /// The shown run's detail, if any.
    pub fn detail(&self) -> Option<&Entity<RunDetailView>> {
        self.detail.as_ref()
    }

    /// Observes the active repository's model (once per repository).
    fn observe_active_model(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let model = AppState::global(cx).workspace.read(cx).active(cx).cloned();
        let id = model.as_ref().map(Entity::entity_id);
        if self.active_model.as_ref().map(|(observed, _)| *observed) == id {
            return;
        }
        self.active_model = model.map(|model| {
            let observing = cx.observe_in(&model, window, |this, _, window, cx| {
                this.follow_repository(window, cx);
            });
            (model.entity_id(), observing)
        });
    }

    /// Re-reads which GitHub repository the active repository belongs to; a different one
    /// starts a new list on the current branch.
    #[expect(
        clippy::used_underscore_binding,
        reason = "the subscriptions are held, never read"
    )]
    fn follow_repository(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.observe_active_model(window, cx);
        let repo = active_github_repository(cx);
        if repo == self.repo {
            return;
        }
        self.repo.clone_from(&repo);
        self.detail = None;
        let focus = self.list_focus.clone();
        let shown = self.shown;
        let branch = current_branch(cx);
        self.list = repo.map(|repo| {
            cx.new(|cx| {
                let mut list = RunListView::new(repo, branch, focus, window, cx);
                list.set_shown(shown, cx);
                list
            })
        });
        self._list_subscriptions = self.list.as_ref().map_or_default(|list| {
            vec![
                cx.subscribe_in(list, window, |this, _, event, window, cx| match event {
                    RunListEvent::Open(run_id) => this.open_run(*run_id, None, window, cx),
                    RunListEvent::Enter(run_id) => {
                        this.open_run(*run_id, None, window, cx);
                        if let Some(detail) = &this.detail {
                            detail.update(cx, |detail, cx| detail.focus_jobs(window, cx));
                        }
                    }
                    RunListEvent::Rerun(target) => {
                        let (RerunTarget::All(run_id)
                        | RerunTarget::Failed(run_id)
                        | RerunTarget::Job(run_id)) = *target;
                        this.open_run(run_id, None, window, cx);
                        let target = *target;
                        if let Some(detail) = &this.detail {
                            detail.update(cx, |_, cx| {
                                RunDetailView::ask_rerun(target, window, cx);
                            });
                        }
                    }
                    RunListEvent::Cancel(run_id) => {
                        this.open_run(*run_id, None, window, cx);
                        if let Some(detail) = &this.detail {
                            detail.update(cx, RunDetailView::cancel_from_list);
                        }
                    }
                }),
                // Until a run is opened, the detail shows the list's first row.
                cx.observe_in(list, window, |this, list, window, cx| {
                    if this.detail.is_none()
                        && let Some(run_id) = list.read(cx).selected()
                    {
                        this.open_run(run_id, None, window, cx);
                    }
                }),
            ]
        });
        cx.notify();
    }

    fn set_shown(&mut self, shown: bool, cx: &mut Context<'_, Self>) {
        if self.shown == shown {
            return;
        }
        self.shown = shown;
        if let Some(list) = &self.list {
            list.update(cx, |list, cx| list.set_shown(shown, cx));
        }
        if let Some(detail) = &self.detail {
            detail.update(cx, |detail, cx| detail.set_shown(shown, cx));
        }
    }

    /// Shows run `run_id`, with job `job_id` selected when given: a run of the screen's
    /// repository, or one of another repository opened here before.
    pub fn open_run(
        &mut self,
        run_id: u64,
        job_id: Option<u64>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(repo) = self.elsewhere.get(&run_id).or(self.repo.as_ref()).cloned() else {
            return;
        };
        self.open_run_of(repo, run_id, job_id, window, cx);
    }

    /// Shows run `run_id` of `repo`, with job `job_id` selected when given. A run of the
    /// screen's repository shows selected in the list and refreshes it after a write.
    pub fn open_run_of(
        &mut self,
        repo: RemoteRepo,
        run_id: u64,
        job_id: Option<u64>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let listed = self.repo.as_ref() == Some(&repo);
        if listed {
            self.elsewhere.remove(&run_id);
            if let Some(list) = &self.list {
                list.update(cx, |list, cx| {
                    if list.selected() != Some(run_id) {
                        list.select(run_id, cx);
                    }
                });
            }
        } else {
            self.elsewhere.insert(run_id, repo.clone());
        }
        if let Some(detail) = &self.detail
            && detail.read(cx).run_id() == run_id
            && *detail.read(cx).repo() == repo
        {
            if let Some(job_id) = job_id {
                detail.update(cx, |detail, cx| detail.select_job(job_id, cx));
            }
            return;
        }
        let also_refresh = self
            .list
            .as_ref()
            .filter(|_| listed)
            .map_or_default(|list| vec![list.read(cx).sync().read(cx).sync_key().to_owned()]);
        let shown = self.shown;
        self.detail = Some(cx.new(|cx| {
            let mut detail = RunDetailView::new(repo, run_id, job_id, also_refresh, window, cx);
            detail.set_shown(shown, cx);
            detail
        }));
        cx.notify();
    }
}

impl ActionsScreen {
    /// The panes for F6: the runs, then the run shown's jobs and log.
    fn panes(&self, cx: &App) -> Vec<Pane> {
        let mut panes = vec![Pane::new("Runs", self.list_focus.clone())];
        if let Some(detail) = &self.detail {
            panes.extend(detail.read(cx).panes(cx));
        }
        panes
    }

    /// Asks GitHub again for the runs and the run shown.
    fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(list) = &self.list {
            list.update(cx, RunListView::refresh);
        }
        if let Some(detail) = &self.detail {
            detail.update(cx, RunDetailView::refresh);
        }
    }
}

impl Focusable for ActionsScreen {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.list_focus.clone()
    }
}

impl Render for ActionsScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        // Drawn means shown (the observer of the shell tells when it is hidden again).
        if !self.shown {
            let entity = cx.entity();
            cx.defer(move |cx| entity.update(cx, |screen, cx| screen.set_shown(true, cx)));
        }
        let colors = cx.theme().colors;
        let Some(list) = self.list.clone() else {
            return div().id("actions").size_full().child(
                Placeholder::new(
                    "actions-no-repository",
                    EmptyState::new("This repository has no GitHub remote."),
                )
                .track_focus(&self.list_focus),
            );
        };
        div()
            .id("actions")
            // F5 refreshes this screen: the runs and the run shown.
            .on_action(cx.listener(|this, _: &Refresh, _, cx| this.refresh(cx)))
            .size_full()
            .flex()
            .child(
                div()
                    .flex_none()
                    .w(metrics::RUN_LIST_WIDTH)
                    .h_full()
                    .border_r(metrics::HAIRLINE)
                    .border_color(colors.border_subtle)
                    .child(list),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .children(self.detail.clone()),
            )
    }
}
