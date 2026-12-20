//! The runs list (the left column): filters, then one two-line row per run.
//!
//! The filters map one to one onto the documented query parameters (`RunFilter`), as one row
//! of menu buttons ([`FilterMenuButton`]): Workflow (the repository's workflows),
//! Status, Event, Branch and Actor. Branch and Actor take typed text, applied once typing
//! pauses or on Enter. The list starts on the current branch showing the newest run of each
//! workflow; the "Show all runs" toggle at the row's end lists every run. Rows show the status icon, the workflow and the run's title (once, when they are the
//! same), then "#1234 push to main · monalisa · 3m 12s" and "12m ago". In a narrow column
//! the details end in an ellipsis; the age stays whole.
//!
//! Keys (`RunList`): ↑/↓, Home and End move the selection (the `Menu` context around it);
//! Enter ([`Open`]) shows the selected run; `/` and Ctrl+F ([`Filter`]) open the Branch menu
//! with its field focused; Shift+F10 and Menu open the selected run's menu; Ctrl+Shift+G
//! ([`OpenOnGitHub`], which elsewhere opens the run shown) opens the selected run's page on
//! GitHub and keeps the run shown.
//!
//! # Writes from the list
//!
//! For an account that may write to the repository, a run's menu (right-click, Shift+F10)
//! re-runs it: "Re-run all jobs…" for a finished run, "Re-run failed jobs…" for one that
//! failed or was cancelled. Both open the run and ask about debug logging first, as the
//! detail's own buttons do. A list row does not say whether one job failed in a run that
//! passed overall, so the detail keeps the finer rule. A run still running has "Cancel run"
//! instead, which opens the run and cancels it at once, as the detail's button does.
//!
//! Every run's menu also has "Copy link" (the run's page on GitHub) beside "Open on GitHub".
//!
//! "Run workflow…" (the form of `dispatch.rs`) is in the same menu, starting on the row's
//! workflow, and is the button of a list without runs: a workflow that only starts by hand
//! has none until someone starts it. The filter row has no room for a sixth control at the
//! column's 420: the Branch menu's value would be cut to nothing. The run's header and the
//! palette offer the form too.
//!
//! A workflow started by hand on a server that does not name the new run refreshes the list
//! once, [`DISPATCH_REFRESH_AFTER`] after GitHub accepted it.

use std::time::Duration;

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Pixels, Point, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task,
    UniformListScrollHandle, Window, div, prelude::FluentBuilder as _, uniform_list,
};
use lycoris_assets::IconName;
use lycoris_git::RemoteRepo;
use lycoris_github::{RunFilter, RunState, StatusFilter, Workflow, WorkflowRun};
use lycoris_state::{RunListScope, RunListWatch, ScopeEvent, ScopeSync, WorkflowsScope};
use lycoris_theme::{ActiveTheme as _, Typography, metrics};
use lycoris_ui::{
    Button, ButtonSize, FilterMenuButton, FilterMenuEvent, FilterValue, Icon, IconButton, Menu,
    MenuEntry, Placeholder, RowSelection, ScrollbarOverlay, Spinner, StyledExt as _, Surface,
    menu_actions, popover_at, row_menu_anchor,
};

use super::access::{Access, RepoAccess, repo_access};
use super::commands::{Filter, Open, OpenOnGitHub, ToggleAllRuns};
use super::dispatch::DispatchDialog;
use super::rerun::RerunTarget;
use crate::AppState;
use crate::accounts::SignIn;
use crate::checks::status::{Status, duration_text, now};
use crate::clock::Age;
use crate::github_status::{self, Body};
use crate::panes::ContextMenu;

/// The events the list offers the documented filter for, in menu order.
pub(crate) const EVENTS: &[&str] = &[
    "push",
    "pull_request",
    "pull_request_target",
    "schedule",
    "workflow_dispatch",
    "merge_group",
    "release",
];

/// How long after GitHub accepted a workflow dispatch without naming the run the list asks
/// again: the new run is listed by then.
pub const DISPATCH_REFRESH_AFTER: Duration = Duration::from_secs(2);

/// How long the Branch and Actor menus wait after the last keystroke before asking GitHub.
const TYPING_PAUSE: Duration = Duration::from_millis(400);

/// One of the list's filters, each a menu button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Facet {
    Workflow,
    Status,
    Event,
    Branch,
    Actor,
}

/// The filter menus, in the row's order.
struct Menus {
    workflow: Entity<FilterMenuButton>,
    status: Entity<FilterMenuButton>,
    event: Entity<FilterMenuButton>,
    branch: Entity<FilterMenuButton>,
    actor: Entity<FilterMenuButton>,
}

impl Menus {
    fn get(&self, facet: Facet) -> &Entity<FilterMenuButton> {
        match facet {
            Facet::Workflow => &self.workflow,
            Facet::Status => &self.status,
            Facet::Event => &self.event,
            Facet::Branch => &self.branch,
            Facet::Actor => &self.actor,
        }
    }
}

/// A free-text filter's value as a query parameter: the trimmed text, or none when blank.
fn text_param(value: &FilterValue) -> Option<String> {
    match value {
        FilterValue::Text(text) => {
            let text = text.trim();
            (!text.is_empty()).then(|| text.to_owned())
        }
        FilterValue::Any | FilterValue::Choice(_) => None,
    }
}

/// A free-text query parameter as the menu's value.
fn text_value(param: Option<&String>) -> FilterValue {
    param.map_or(FilterValue::Any, |text| {
        FilterValue::Text(SharedString::from(text.clone()))
    })
}

/// The label of a status filter in its menu.
pub(crate) fn status_label(status: StatusFilter) -> &'static str {
    match status {
        StatusFilter::InProgress => "In progress",
        StatusFilter::Queued => "Queued",
        StatusFilter::Waiting => "Waiting",
        StatusFilter::Completed => "Completed",
        StatusFilter::Success => "Success",
        StatusFilter::Failure => "Failure",
        StatusFilter::Cancelled => "Cancelled",
        StatusFilter::Skipped => "Skipped",
        StatusFilter::ActionRequired => "Action required",
    }
}

/// How long a run took, or has taken so far while it runs; nothing while it waits to start.
pub(crate) fn run_duration(run: &WorkflowRun) -> Option<chrono::TimeDelta> {
    match run.state {
        RunState::Queued | RunState::Waiting => None,
        RunState::InProgress => run.started_at.map(|started| now() - started),
        _ => run.duration(),
    }
}

/// The second line of a run's row before its age: "#1234 push to main · monalisa · 3m 12s"
/// ([`run_age`] follows). The least telling details come last, so an ellipsis takes them
/// first.
pub(crate) fn run_meta(run: &WorkflowRun) -> String {
    let trigger = match &run.branch {
        Some(branch) => format!("#{} {} to {branch}", run.run_number, run.event),
        None => format!("#{} {}", run.run_number, run.event),
    };
    let mut parts = vec![trigger];
    parts.extend(run.actor.clone());
    let duration = duration_text(run_duration(run));
    if !duration.is_empty() {
        parts.push(duration);
    }
    parts.join(" · ")
}

/// The run's title when it says more than its workflow's name: a run started by hand or on
/// a schedule is titled with the workflow's name, which the row already shows.
pub(crate) fn distinct_title(run: &WorkflowRun) -> Option<&str> {
    (run.title.trim() != run.workflow_name.trim()).then_some(run.title.as_str())
}

/// The run's age ("12m ago"), with the full time on hover.
pub(crate) fn run_age(run: &WorkflowRun) -> Age {
    Age::short(("run-age", run.id), run.created_at.timestamp()).ago()
}

/// What the list tells its screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunListEvent {
    /// Show this run (a click).
    Open(u64),
    /// Show this run and move the keyboard into it (Enter).
    Enter(u64),
    /// Show this run and ask about re-running it (the row's menu).
    Rerun(RerunTarget),
    /// Show this run and cancel it (the row's menu, while it runs).
    Cancel(u64),
}

/// Whether "Re-run all jobs…" applies to a run in `state`: it finished, and is not a fork's
/// run still waiting for approval.
pub(crate) fn offers_rerun_all(state: RunState) -> bool {
    state.is_terminal() && state != RunState::ActionRequired
}

/// A "Run workflow…" asked for before the workflows and the account's access arrived.
#[derive(Clone, Copy)]
struct WantedForm {
    /// The workflow the form starts on, when the asker named one.
    workflow: Option<u64>,
}

/// The runs list of one repository. See the module docs.
pub struct RunListView {
    focus: FocusHandle,
    repo: RemoteRepo,
    filter: RunFilter,
    show_all: bool,
    /// The list's watch of its runs, shared with the badge's when the filters match.
    watch: Entity<RunListWatch>,
    sync: Entity<ScopeSync<RunListScope>>,
    workflows: Entity<ScopeSync<WorkflowsScope>>,
    menus: Menus,
    selected: Option<u64>,
    shown: bool,
    scroll: UniformListScrollHandle,
    typing: Option<Task<()>>,
    access: Entity<RepoAccess>,
    /// The open menu of a run, and where it was asked for.
    row_menu: Option<(Point<Pixels>, Entity<Menu>)>,
    /// "Run workflow…" was asked for before the workflows and the account's access
    /// arrived: the form opens when both have.
    dispatch_wanted: Option<WantedForm>,
    /// The one refresh after a dispatch that named no run.
    dispatch_refresh: Option<Task<()>>,
    _sync_changes: Subscription,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<RunListEvent> for RunListView {}

impl std::fmt::Debug for RunListView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunListView")
            .field("repo", &self.repo)
            .field("filter", &self.filter)
            .finish_non_exhaustive()
    }
}

impl RunListView {
    /// The list of `repo`'s runs, starting on `branch` (the current branch, if any). `focus`
    /// is the rows' focus handle, kept by the screen across repositories.
    pub(crate) fn new(
        repo: RemoteRepo,
        branch: Option<String>,
        focus: FocusHandle,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let filter = RunFilter {
            branch,
            ..RunFilter::default()
        };
        let mut choice_menu = |id: &'static str, label: &'static str, any: &'static str| {
            cx.new(|cx| FilterMenuButton::new(id, label, window, cx).any_label(any))
        };
        let menus = Menus {
            workflow: choice_menu("actions-filter-workflow", "Workflow", "All workflows"),
            status: choice_menu("actions-filter-status", "Status", "Any status"),
            event: choice_menu("actions-filter-event", "Event", "Any event"),
            branch: cx.new(|cx| {
                FilterMenuButton::new("actions-filter-branch", "Branch", window, cx).free_text()
            }),
            actor: cx.new(|cx| {
                FilterMenuButton::new("actions-filter-actor", "Actor", window, cx).free_text()
            }),
        };
        menus.status.update(cx, |menu, cx| {
            let labels = StatusFilter::ALL
                .iter()
                .map(|status| status_label(*status).into());
            menu.set_choices(labels.collect(), cx);
        });
        menus.event.update(cx, |menu, cx| {
            menu.set_choices(EVENTS.iter().map(|event| (*event).into()).collect(), cx);
        });
        let context = AppState::global(cx).github.clone();
        let workflows =
            cx.new(|cx| ScopeSync::new(WorkflowsScope { repo: repo.clone() }, context, cx));
        let (watch, sync, sync_changes) = Self::new_sync(&repo, &filter, cx);
        let access = repo_access(cx);
        let mut subscriptions = vec![
            cx.observe_in(&workflows, window, |this, _, window, cx| {
                this.sync_menus(cx);
                if let Some(wanted) = this.dispatch_wanted {
                    this.run_workflow(wanted.workflow, window, cx);
                }
                cx.notify();
            }),
            cx.observe_in(&access, window, |this, _, window, cx| {
                if let Some(wanted) = this.dispatch_wanted {
                    this.run_workflow(wanted.workflow, window, cx);
                }
                cx.notify();
            }),
        ];
        for facet in [
            Facet::Workflow,
            Facet::Status,
            Facet::Event,
            Facet::Branch,
            Facet::Actor,
        ] {
            subscriptions.push(cx.subscribe(
                menus.get(facet),
                move |this, _, event: &FilterMenuEvent, cx| this.on_menu_event(facet, event, cx),
            ));
        }
        // The runs may already be loaded (the badge watches the same scope): select the first
        // once the screen follows the list, as when they arrive.
        let this = cx.weak_entity();
        cx.defer(move |cx| {
            this.update(cx, |this, cx| {
                this.select_first_if_none(cx);
                cx.notify();
            })
            .ok();
        });
        let mut view = Self {
            focus,
            repo,
            filter,
            show_all: false,
            watch,
            sync,
            workflows,
            menus,
            selected: None,
            shown: false,
            scroll: UniformListScrollHandle::new(),
            typing: None,
            access,
            row_menu: None,
            dispatch_wanted: None,
            dispatch_refresh: None,
            _sync_changes: sync_changes,
            _subscriptions: subscriptions,
        };
        view.sync_menus(cx);
        view
    }

    /// A hidden watch of `filter`'s runs in `repo`, its scope, and the subscription that
    /// redraws the list when the runs change.
    fn new_sync(
        repo: &RemoteRepo,
        filter: &RunFilter,
        cx: &mut Context<'_, Self>,
    ) -> (
        Entity<RunListWatch>,
        Entity<ScopeSync<RunListScope>>,
        Subscription,
    ) {
        let scope = RunListScope {
            repo: repo.clone(),
            filter: filter.clone(),
        };
        let watch = super::badge::watch(scope, cx);
        let sync = watch.read(cx).sync().clone();
        let subscription = cx.subscribe(&sync, |this, _, event: &ScopeEvent, cx| {
            if matches!(event, ScopeEvent::Changed) {
                this.select_first_if_none(cx);
                cx.notify();
            }
        });
        (watch, sync, subscription)
    }

    /// The scope behind the rows (for the screen's refresh and the run controls' refreshes).
    pub(crate) fn sync(&self) -> &Entity<ScopeSync<RunListScope>> {
        &self.sync
    }

    /// What the list asks GitHub for.
    pub fn filter(&self) -> &RunFilter {
        &self.filter
    }

    /// Whether every run shows, not only each workflow's newest.
    pub fn shows_all(&self) -> bool {
        self.show_all
    }

    /// The selected run.
    pub fn selected(&self) -> Option<u64> {
        self.selected
    }

    /// The open row menu (right click, Shift+F10), if any.
    pub fn row_menu(&self) -> Option<&Entity<Menu>> {
        self.row_menu.as_ref().map(|(_, menu)| menu)
    }

    /// Selects `run_id` (a run opened from elsewhere shows selected when listed).
    pub(crate) fn select(&mut self, run_id: u64, cx: &mut Context<'_, Self>) {
        self.selected = Some(run_id);
        if let Some(index) = self.visible(cx).iter().position(|run| run.id == run_id) {
            self.scroll
                .scroll_to_item(index, gpui::ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    /// Starts or stops revalidating.
    pub(crate) fn set_shown(&mut self, shown: bool, cx: &mut Context<'_, Self>) {
        if self.shown == shown {
            return;
        }
        self.shown = shown;
        self.watch
            .update(cx, |watch, cx| watch.set_shown(shown, cx));
        self.workflows
            .update(cx, |sync, cx| sync.set_shown(shown, cx));
    }

    /// Asks GitHub now.
    pub(crate) fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        self.sync.update(cx, ScopeSync::refresh);
        self.workflows.update(cx, ScopeSync::refresh);
    }

    /// Whether writes are offered: the account may write to the repository, or GitHub
    /// didn't say. Starts reading the answer when it isn't known.
    fn may_write(&self, cx: &mut Context<'_, Self>) -> bool {
        let repo = self.repo.clone();
        self.access
            .update(cx, |access, cx| access.access(&repo, cx))
            .offers_writes()
    }

    /// Whether "Run workflow…" is offered: the repository has a workflow that can run, and the
    /// account may write. The workflows are looked at first: a repository with none never
    /// asks GitHub for the account's access.
    fn offers_dispatch(&self, cx: &mut Context<'_, Self>) -> bool {
        self.workflow_list(cx)
            .iter()
            .any(|workflow| workflow.active)
            && self.may_write(cx)
    }

    /// Opens the "Run workflow" form, starting on the workflow the list is filtered to, else
    /// on `workflow` when given. While the workflows or the account's access are still being
    /// read, the form opens when both have arrived (and not at all for a read-only account).
    pub fn run_workflow(
        &mut self,
        workflow: Option<u64>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let repo = self.repo.clone();
        let access = self
            .access
            .update(cx, |access, cx| access.access(&repo, cx));
        let workflows = self.workflows.read(cx).value().cloned();
        let (false, Some(workflows)) = (access == Access::Reading, workflows) else {
            // Workflows that could not be read are not waited for: a form that opened by
            // itself minutes later would be a surprise.
            let unreadable = self.workflows.read(cx).problem().is_some();
            self.dispatch_wanted = (!unreadable).then_some(WantedForm { workflow });
            return;
        };
        self.dispatch_wanted = None;
        if !access.offers_writes() {
            return;
        }
        DispatchDialog::open(
            self.repo.clone(),
            &workflows,
            self.filter.workflow.or(workflow),
            cx.weak_entity(),
            window,
            cx,
        );
    }

    /// The "Run workflow…" button of a list without runs, when it is offered.
    fn dispatch_button(&self, cx: &mut Context<'_, Self>) -> Option<AnyElement> {
        self.offers_dispatch(cx).then(|| {
            Button::new("actions-run-workflow", "Run workflow…")
                .size(ButtonSize::Sm)
                .on_click(cx.listener(|this, _, window, cx| this.run_workflow(None, window, cx)))
                .into_any_element()
        })
    }

    /// Asks GitHub for the runs once more, [`DISPATCH_REFRESH_AFTER`] from now: a workflow
    /// was started and GitHub did not say which run that is.
    pub(crate) fn refresh_after_dispatch(&mut self, cx: &mut Context<'_, Self>) {
        self.dispatch_refresh = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DISPATCH_REFRESH_AFTER).await;
            this.update(cx, |this, cx| {
                this.dispatch_refresh = None;
                this.sync.update(cx, ScopeSync::refresh);
            })
            .ok();
        }));
    }

    /// Opens the menu of run `run_id` at `position` (window coordinates).
    fn open_row_menu(
        &mut self,
        run_id: u64,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some((state, workflow, url)) = self
            .visible(cx)
            .iter()
            .find(|run| run.id == run_id)
            .map(|run| (run.state, run.workflow_id, run.html_url.clone()))
        else {
            return;
        };
        self.select(run_id, cx);
        let may_write = self.may_write(cx);
        let dispatch = self.offers_dispatch(cx);
        let web_key = crate::diff_pane::shortcut_text(&OpenOnGitHub, &self.focus, window, cx);
        let list = cx.weak_entity();
        let menu = Menu::build(window, cx, |menu| {
            let rerun = |target: RerunTarget| {
                let list = list.clone();
                move |_: &mut Window, cx: &mut App| {
                    list.update(cx, |_, cx| cx.emit(RunListEvent::Rerun(target)))
                        .ok();
                }
            };
            let menu = if may_write {
                menu.entry(
                    MenuEntry::new("Re-run all jobs…", rerun(RerunTarget::All(run_id)))
                        .disabled(!offers_rerun_all(state)),
                )
                .entry(
                    MenuEntry::new("Re-run failed jobs…", rerun(RerunTarget::Failed(run_id)))
                        .disabled(!state.is_failure()),
                )
            } else {
                menu
            };
            let menu = if may_write && !state.is_terminal() {
                let list = list.clone();
                menu.entry(MenuEntry::new("Cancel run", move |_, cx| {
                    list.update(cx, |_, cx| cx.emit(RunListEvent::Cancel(run_id)))
                        .ok();
                }))
            } else {
                menu
            };
            let menu = if dispatch {
                let list = list.clone();
                menu.entry(MenuEntry::new("Run workflow…", move |window, cx| {
                    list.update(cx, |list, cx| {
                        list.run_workflow(Some(workflow), window, cx);
                    })
                    .ok();
                }))
            } else {
                menu
            };
            let menu = if may_write { menu.separator() } else { menu };
            let link = url.clone();
            let mut web = MenuEntry::new("Open on GitHub", move |_, cx| {
                github_status::open_web(&url, cx);
            });
            if let Some(key) = web_key {
                web = web.shortcut(key);
            }
            menu.entry(web)
                .entry(MenuEntry::new("Copy link", move |_, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(link.clone()));
                }))
        });
        cx.subscribe(&menu, |this, _, _: &gpui::DismissEvent, cx| {
            this.row_menu = None;
            cx.notify();
        })
        .detach();
        self.row_menu = Some((position, menu));
        cx.notify();
    }

    /// Shift+F10 or Menu in the list: the selected run's menu, below its row.
    fn open_row_menu_from_keyboard(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(run_id) = self.selected else {
            return;
        };
        let Some(index) = self.visible(cx).iter().position(|run| run.id == run_id) else {
            return;
        };
        self.scroll
            .scroll_to_item(index, gpui::ScrollStrategy::Nearest);
        if let Some(position) = row_menu_anchor(&self.scroll, index, metrics::KEYBOARD_MENU_INSET) {
            self.open_row_menu(run_id, position, window, cx);
        }
    }

    /// Lists runs matching `filter` (the other controls keep their values).
    #[expect(
        clippy::used_underscore_binding,
        reason = "the subscription is held, never read"
    )]
    pub fn set_filter(&mut self, filter: RunFilter, cx: &mut Context<'_, Self>) {
        if filter == self.filter {
            return;
        }
        self.filter = filter;
        let (watch, sync, subscription) = Self::new_sync(&self.repo, &self.filter, cx);
        if self.shown {
            watch.update(cx, |watch, cx| watch.set_shown(true, cx));
        }
        // The old watch goes with the old filter, which hides it.
        self.watch = watch;
        self.sync = sync;
        self._sync_changes = subscription;
        self.selected = None;
        self.select_first_if_none(cx);
        self.sync_menus(cx);
        cx.notify();
    }

    /// The filter menus' values (and the workflows menu's choices) from the filter, without
    /// their events.
    fn sync_menus(&mut self, cx: &mut Context<'_, Self>) {
        let workflows: Vec<(u64, SharedString)> = self
            .workflow_list(cx)
            .iter()
            .map(|workflow| (workflow.id, workflow.name.clone().into()))
            .collect();
        let filter = &self.filter;
        let workflow = filter
            .workflow
            .and_then(|id| workflows.iter().position(|(item, _)| *item == id))
            .map_or(FilterValue::Any, FilterValue::Choice);
        let status = filter
            .status
            .and_then(|status| StatusFilter::ALL.iter().position(|item| *item == status))
            .map_or(FilterValue::Any, FilterValue::Choice);
        let event = filter
            .event
            .as_deref()
            .and_then(|event| EVENTS.iter().position(|item| *item == event))
            .map_or(FilterValue::Any, FilterValue::Choice);
        let values = [
            (Facet::Workflow, workflow),
            (Facet::Status, status),
            (Facet::Event, event),
            (Facet::Branch, text_value(filter.branch.as_ref())),
            (Facet::Actor, text_value(filter.actor.as_ref())),
        ];
        self.menus.workflow.update(cx, |menu, cx| {
            menu.set_choices(workflows.into_iter().map(|(_, name)| name).collect(), cx);
        });
        for (facet, value) in values {
            self.menus.get(facet).update(cx, |menu, cx| {
                if *menu.value() != value {
                    menu.set_value(value, cx);
                }
            });
        }
    }

    /// A menu's change: the filter with that parameter set, at once; typed text in Branch
    /// or Actor once typing pauses.
    fn on_menu_event(&mut self, facet: Facet, event: &FilterMenuEvent, cx: &mut Context<'_, Self>) {
        match event {
            FilterMenuEvent::Changed(value) => {
                self.typing = None;
                let filter = self.filter_with(facet, value, cx);
                self.set_filter(filter, cx);
            }
            FilterMenuEvent::Typed(text) => {
                let value = FilterValue::Text(text.clone());
                self.typing = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(TYPING_PAUSE).await;
                    this.update(cx, |this, cx| {
                        let filter = this.filter_with(facet, &value, cx);
                        this.set_filter(filter, cx);
                    })
                    .ok();
                }));
            }
        }
    }

    /// The filter with `facet`'s parameter set from its menu's `value` (one to one onto
    /// `RunFilter`).
    fn filter_with(&self, facet: Facet, value: &FilterValue, cx: &App) -> RunFilter {
        let choice = |value: &FilterValue| match value {
            FilterValue::Choice(index) => Some(*index),
            FilterValue::Any | FilterValue::Text(_) => None,
        };
        let mut filter = self.filter.clone();
        match facet {
            Facet::Workflow => {
                let workflows = self.workflow_list(cx);
                filter.workflow = choice(value)
                    .and_then(|index| workflows.get(index))
                    .map(|workflow| workflow.id);
            }
            Facet::Status => {
                filter.status =
                    choice(value).and_then(|index| StatusFilter::ALL.get(index).copied());
            }
            Facet::Event => {
                filter.event = choice(value)
                    .and_then(|index| EVENTS.get(index))
                    .map(|event| (*event).to_owned());
            }
            Facet::Branch => filter.branch = text_param(value),
            Facet::Actor => filter.actor = text_param(value),
        }
        filter
    }

    /// Shows every run, or each workflow's newest.
    pub fn toggle_all(&mut self, cx: &mut Context<'_, Self>) {
        self.show_all = !self.show_all;
        // Back to each workflow's newest run, an older run that was selected is no longer
        // listed: the keys and the row menu would act on a row nobody sees.
        self.select_first_if_none(cx);
        cx.notify();
    }

    /// The rows shown, in order.
    pub fn visible<'a>(&self, cx: &'a App) -> Vec<&'a WorkflowRun> {
        let Some(list) = self.sync.read(cx).value() else {
            return Vec::new();
        };
        if self.show_all {
            list.runs.iter().collect()
        } else {
            list.latest_per_workflow()
        }
    }

    fn workflow_list<'a>(&self, cx: &'a App) -> &'a [Workflow] {
        self.workflows.read(cx).value().map_or(&[], Vec::as_slice)
    }

    fn select_first_if_none(&mut self, cx: &mut Context<'_, Self>) {
        let visible: Vec<u64> = self.visible(cx).iter().map(|run| run.id).collect();
        if self
            .selected
            .is_none_or(|selected| !visible.contains(&selected))
        {
            self.selected = visible.first().copied();
        }
    }

    fn move_selection(&mut self, step: isize, cx: &mut Context<'_, Self>) {
        let visible: Vec<u64> = self.visible(cx).iter().map(|run| run.id).collect();
        if visible.is_empty() {
            return;
        }
        let current = self
            .selected
            .and_then(|selected| visible.iter().position(|id| *id == selected));
        let last = visible.len() - 1;
        let index = match (current, step) {
            (None, _) | (Some(_), isize::MIN) => 0,
            (Some(_), isize::MAX) => last,
            (Some(index), step) => index.saturating_add_signed(step).min(last),
        };
        if let Some(&id) = visible.get(index) {
            self.select(id, cx);
        }
    }

    fn open_selected(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(id) = self.selected {
            cx.emit(RunListEvent::Enter(id));
        }
    }

    /// Ctrl+Shift+G: the selected run's page on GitHub; the run shown stays.
    fn open_selected_on_github(&self, cx: &mut Context<'_, Self>) {
        let Some(id) = self.selected else {
            return;
        };
        let url = self
            .visible(cx)
            .iter()
            .find(|run| run.id == id)
            .map(|run| run.html_url.clone());
        if let Some(url) = url {
            github_status::open_web(&url, cx);
        }
    }

    /// The filter row: the five menus, then the "Show all runs" toggle at its end.
    fn render_filters(&self, cx: &mut Context<'_, Self>) -> AnyElement {
        let theme = cx.theme();
        div()
            .debug_selector(|| "actions-filters".into())
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .p_2()
            .border_b(metrics::HAIRLINE)
            .border_color(theme.colors.border_subtle)
            .child(self.menus.workflow.clone())
            .child(self.menus.status.clone())
            .child(self.menus.event.clone())
            .child(self.menus.branch.clone())
            .child(self.menus.actor.clone())
            .child(div().flex_1())
            .child(
                div()
                    .flex_none()
                    .debug_selector(|| "actions-show-all".into())
                    .child(
                        IconButton::new("actions-show-all", IconName::History)
                            .toggled(self.show_all)
                            .tooltip(
                                if self.show_all {
                                    "Show each workflow's newest run"
                                } else {
                                    "Show all runs"
                                },
                                None,
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_all(cx))),
                    ),
            )
            .into_any_element()
    }

    fn render_row(
        &self,
        index: usize,
        run: &WorkflowRun,
        focused: bool,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let selection = match (self.selected == Some(run.id), focused) {
            (false, _) => RowSelection::None,
            (true, true) => RowSelection::Focused,
            (true, false) => RowSelection::Unfocused,
        };
        let fill = match selection {
            RowSelection::None => None,
            RowSelection::Focused => Some(Surface::Panel.selection(&colors)),
            RowSelection::Unfocused => Some(colors.sel_panel),
        };
        let meta = match selection {
            RowSelection::None => colors.meta_text_on(&[
                Surface::Panel.background(&colors),
                Surface::Panel.hover(&colors),
            ]),
            RowSelection::Focused | RowSelection::Unfocused => colors.text_secondary,
        };
        let status = Status::of_run(run.state);
        let icon: AnyElement = if status.spinning {
            Spinner::new(("actions-row-spinner", index))
                .size(metrics::ICON_MD)
                .color(status.tone.color(&colors))
                .immediate()
                .into_any_element()
        } else {
            Icon::new(status.icon)
                .color(status.tone.color(&colors))
                .into_any_element()
        };
        let id = run.id;
        let url = run.html_url.clone();
        div()
            .id(("actions-row", index))
            .debug_selector(move || format!("actions-row-{index}"))
            .flex()
            .flex_col()
            .justify_center()
            .gap_1()
            .w_full()
            .h(cx.theme().two_line_row_height())
            .px(cx.theme().row_padding())
            .rounded(metrics::RADIUS_MD)
            .when_some(fill, gpui::Styled::bg)
            .when(fill.is_none(), |row| {
                row.hover(move |row| row.bg(Surface::Panel.hover(&colors)))
            })
            // Ctrl+click: the run's page on GitHub, the list stays.
            .on_click(cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                this.focus.focus(window, cx);
                this.select(id, cx);
                if event.modifiers().secondary(cx) {
                    github_status::open_web(&url, cx);
                } else {
                    cx.emit(RunListEvent::Open(id));
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                    this.focus.focus(window, cx);
                    this.open_row_menu(id, event.position, window, cx);
                }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(icon)
                    .child(
                        div()
                            .flex_none()
                            .max_w(gpui::relative(0.5))
                            .truncate()
                            .type_style(theme.typography.md_medium())
                            .text_color(colors.text_primary)
                            .child(run.workflow_name.clone()),
                    )
                    .children(distinct_title(run).map(|title| {
                        div()
                            .debug_selector(move || format!("actions-row-title-{index}"))
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .type_style(theme.typography.md())
                            .text_color(colors.text_secondary)
                            .child(title.to_owned())
                    })),
            )
            .child(
                div()
                    .flex()
                    .gap_3()
                    .min_w_0()
                    .pl(metrics::ICON_MD + metrics::DIFF_LINE_NUMBER_PADDING)
                    .type_style(theme.typography.sm())
                    .font_features(Typography::tabular_features())
                    .text_color(meta)
                    .child(
                        div()
                            .debug_selector(move || format!("actions-row-meta-{index}"))
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(run_meta(run)),
                    )
                    .child(div().flex_none().child(run_age(run))),
            )
            .into_any_element()
    }

    fn render_rows(&self, window: &mut Window, cx: &mut Context<'_, Self>) -> AnyElement {
        let count = self.visible(cx).len();
        let focused = self.focus.contains_focused(window, cx);
        let view = cx.entity();
        let list = uniform_list("actions-rows", count, move |range, _, cx| {
            view.update(cx, |this, cx| {
                let runs: Vec<WorkflowRun> = this
                    .visible(cx)
                    .into_iter()
                    .skip(range.start)
                    .take(range.len())
                    .cloned()
                    .collect();
                runs.iter()
                    .enumerate()
                    .map(|(offset, run)| this.render_row(range.start + offset, run, focused, cx))
                    .collect::<Vec<_>>()
            })
        })
        .track_scroll(&self.scroll)
        .size_full();
        let scroll = self.scroll.0.borrow().base_handle.clone();
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .px_2()
            .py_1()
            .child(list)
            .child(ScrollbarOverlay::new("actions-rows-scrollbar", scroll).persistent())
            .into_any_element()
    }

    fn render_body(&self, window: &mut Window, cx: &mut Context<'_, Self>) -> AnyElement {
        let sync = self.sync.read(cx);
        let problem = sync.problem().cloned();
        let loading = sync.is_loading() || sync.is_fetching();
        let synced_at = sync.synced_at();
        let has_value = sync.value().is_some();
        let rows = self.visible(cx).len();
        let filtered = self.filter != RunFilter::default();
        match github_status::body(rows, has_value, loading, problem.as_ref()) {
            Body::Rows => {
                let this = cx.entity().downgrade();
                let banner = problem
                    .as_ref()
                    .and_then(|problem| {
                        github_status::banner("actions-banner", problem, synced_at, move |_, cx| {
                            // Gone with the list: nothing left to ask for.
                            this.update(cx, Self::refresh).ok();
                        })
                    })
                    .map(|banner| div().flex_none().px_2().pt_2().child(banner));
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .children(banner)
                    .child(self.render_rows(window, cx))
                    .into_any_element()
            }
            Body::Loading => {
                Placeholder::spinner("actions-loading", "actions-list-spinner").into_any_element()
            }
            Body::Empty if filtered => github_status::empty(
                "actions-empty",
                "No workflow runs.",
                Some("No run matches these filters.".to_owned()),
                self.dispatch_button(cx),
            ),
            Body::Empty if self.workflow_list(cx).is_empty() => github_status::empty(
                "actions-empty",
                "No workflow runs.",
                Some("This repository has no GitHub Actions workflows.".to_owned()),
                None,
            ),
            Body::Empty => github_status::empty(
                "actions-empty",
                "No workflow runs.",
                Some("None of this repository's workflows has run yet.".to_owned()),
                self.dispatch_button(cx),
            ),
            Body::SignedOut => github_status::empty(
                "actions-signed-out",
                "Sign in to see workflow runs.",
                None,
                Some(
                    Button::new("actions-sign-in", "Sign in")
                        .size(ButtonSize::Sm)
                        .on_click(|_, window: &mut Window, cx: &mut App| {
                            window.dispatch_action(Box::new(SignIn), cx);
                        })
                        .into_any_element(),
                ),
            ),
            Body::NoAccess => github_status::empty(
                "actions-no-access",
                "This account can't see this repository's workflow runs.",
                Some("Ask for access, or sign in with an account that has it.".to_owned()),
                None,
            ),
            Body::Problem(problem) => {
                let this = cx.entity().downgrade();
                github_status::problem_state(
                    "actions-problem",
                    "actions-retry",
                    &problem,
                    move |_, cx| {
                        this.update(cx, Self::refresh).ok();
                    },
                )
            }
        }
    }
}

impl Focusable for RunListView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for RunListView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let filters = self.render_filters(cx);
        let body = self.render_body(window, cx);
        let menu = self
            .row_menu
            .as_ref()
            .map(|(position, menu)| popover_at(*position, menu.clone()));
        div()
            .id("actions-list")
            .flex()
            .flex_col()
            .size_full()
            .child(filters)
            .child(
                div()
                    .key_context("Menu")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("actions-list-rows")
                            .key_context("RunList")
                            .track_focus(&self.focus)
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h_0()
                            .on_action(cx.listener(|this, _: &menu_actions::SelectNext, _, cx| {
                                this.move_selection(1, cx);
                            }))
                            .on_action(cx.listener(
                                |this, _: &menu_actions::SelectPrevious, _, cx| {
                                    this.move_selection(-1, cx);
                                },
                            ))
                            .on_action(cx.listener(|this, _: &menu_actions::SelectFirst, _, cx| {
                                this.move_selection(isize::MIN, cx);
                            }))
                            .on_action(cx.listener(|this, _: &menu_actions::SelectLast, _, cx| {
                                this.move_selection(isize::MAX, cx);
                            }))
                            .on_action(cx.listener(|this, _: &Open, _, cx| this.open_selected(cx)))
                            .on_action(cx.listener(|this, _: &OpenOnGitHub, _, cx| {
                                this.open_selected_on_github(cx);
                            }))
                            .on_action(cx.listener(|this, _: &ToggleAllRuns, _, cx| {
                                this.toggle_all(cx);
                            }))
                            .on_action(cx.listener(|this, _: &Filter, window, cx| {
                                this.menus
                                    .branch
                                    .update(cx, |menu, cx| menu.open(window, cx));
                            }))
                            .on_action(cx.listener(|this, _: &ContextMenu, window, cx| {
                                this.open_row_menu_from_keyboard(window, cx);
                            }))
                            .child(body),
                    ),
            )
            .children(menu)
    }
}
