//! The application shell: the window frame and its four regions, navigation between
//! screens, and the slots feature modules fill.
//!
//! # Regions
//!
//! Title bar (40 px), sidebar (224 px, or the 48 px rail), the sheet that holds the current
//! [`Screen`], and the status bar (28 px), inside the client-side decorated frame.
//!
//! # Navigation
//!
//! [`Shell::navigate`] shows a screen. Each screen's view is built on its first visit and
//! kept while the window lives, so its scroll position and selection survive switching. The
//! shown screen receives focus, and its subtree sits inside the `Workspace` key context.
//!
//! # Routing
//!
//! While no repository is active the sheet shows the first-run screen; when one becomes
//! active it shows [`home_screen`](crate::screens::home_screen). Losing the active repository
//! leaves a repository screen for the first-run screen; other screens (Settings) stay.
//! Each repository remembers the repository screen it showed last: switching back to it
//! shows that screen again (with the item its screen kept open) once it is available,
//! unless Settings is showing.
//!
//! # Remembered across restarts
//!
//! Three things come back at the next launch, through [`crate::ui_state`] (read from memory
//! when the shell is built, saved in the background): each repository's last screen, so the
//! first repository screen a launch shows is the one it was left on, never the home screen
//! first; the sidebar the user chose with [`ToggleSidebar`]; and the window's size and place,
//! recorded once the window has rested after a move or a resize.
//!
//! # Slots and screen status
//!
//! Feature modules put their views into named places in the title bar
//! ([`TitlebarSlot`]) and the status bar ([`StatusSlot`]). The shell only arranges them.
//!
//! Each screen declares its status-bar content when it is built ([`ScreenStatus`]: a summary
//! view such as "2 of 12 files staged" and up to two key hints). The shell keeps it with the
//! screen and draws only the current screen's, so switching screens can never leave one
//! screen's text behind or let two screens overwrite each other.
//!
//! # Banners
//!
//! Banner notices are drawn by the shell across the top of the sheet, above every
//! screen: the app-wide ones and the active repository's. A screen never hosts its own.
//!
//! # Layers
//!
//! Above the regions, bottom to top: the current toast (bottom left of the sheet), the open
//! dialog (mounted at the window root so its scrim covers everything), and the command
//! palette.
//!
//! Every dialog opens with [`Shell::open_dialog`], which builds it and remembers the focus
//! from *before* it was built, and closes with [`close_dialog`], which puts that focus back
//! (`dialogs`).
//!
//! # Window focus
//!
//! The keyboard must never go dead. When nothing in the window has focus any more (the
//! focused element was removed: a popover closed under a click, a row went away), the shell
//! focuses the open dialog, else the open palette, else the current screen
//! (`restore_focus`). It never moves focus that some element still holds. After every frame
//! it also checks that a key context applies at all: focus handed back to an element that
//! was rebuilt meanwhile is "held" but drawn nowhere, which GPUI does not report
//! (`refocus_if_dead`).
//!
//! When the window gains focus, edits to `keymap.toml` and `settings.toml` made in another
//! program apply, warm repositories refresh, and the sync service refreshes the pull request.
//! While the window is hidden, checks are polled more slowly.

mod dialogs;
mod pane_focus;
mod sidebar;
mod status_bar;
mod titlebar;
mod window_frame;

use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::time::Instant;

use gpui::{
    Action, AnyElement, AnyView, App, AppContext as _, BorrowAppContext as _, Context,
    DismissEvent, Entity, ExternalPaths, FocusHandle, Focusable, InteractiveElement, IntoElement,
    ParentElement, PathBuilder, Pixels, Point, Render, SharedString,
    StatefulInteractiveElement as _, Styled, Subscription, Task, Window, actions, canvas, deferred,
    div, point, prelude::FluentBuilder as _,
};
use lycoris_state::{
    RefreshScope, SettingsModel, SyncService, WindowActivity, Workspace, WorkspaceEvent,
};
use lycoris_store::RepoId;
use lycoris_theme::{ActiveTheme, Theme, Typography, metrics};
use lycoris_ui::{Menu, StyledExt};

use crate::{
    ActiveRepository, AppState,
    actions::{ApplicationMenu, ToggleFullScreen},
    app_menu,
    commands::CommandRegistry,
    goto, keymap, notices,
    palette::{
        self, GoToLine, Mode, Palette, PaletteEvent,
        item::{self, Item},
    },
    panes, repositories,
    screens::{self, Screen, ScreenView, SidebarBadge},
    task_center::{self, TaskIndicator},
    ui_state,
};

pub(crate) use dialogs::{close_dialog, dialog_handler};
pub use window_frame::ForceClientDecorations;

actions!(
    workspace,
    [
        /// Switches the sidebar between the full sidebar and the icon rail.
        ToggleSidebar,
        /// Re-reads the active repository from disk.
        Refresh,
    ]
);

/// How the sidebar is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidebarMode {
    /// The 224 px sidebar with labels.
    Expanded,
    /// The 48 px icon rail.
    Rail,
}

/// Places in the title bar that feature modules fill, left to right.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TitlebarSlot {
    /// The repository switcher, aligned with the sidebar column. The repositories feature
    /// fills it, or puts its "Add repository" action here while none is added.
    RepositorySwitcher,
    /// The branch switcher.
    BranchSwitcher,
    /// The primary sync button.
    SyncButton,
    /// The current branch's pull request and checks.
    PullRequestIndicator,
}

/// Places on the left of the status bar that feature modules fill, left to right, after the
/// current screen's summary (`ScreenStatus`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum StatusSlot {
    /// When the repository was last fetched.
    LastFetch,
    /// Running background operations.
    BackgroundWork,
    /// The offline state.
    Offline,
    /// GitHub's rate limit and when it resets.
    RateLimit,
}

/// A contextual key hint in the status bar: the keycaps of `action`'s binding in the active
/// keymap, then `label`. Hidden when the action has no binding.
#[derive(Debug)]
struct StatusHint {
    /// The action whose binding is shown.
    action: Box<dyn Action>,
    /// The verb after the keycaps: "Commit".
    label: SharedString,
}

/// The most contextual hints the status bar shows before "Commands".
const MAX_STATUS_HINTS: usize = 2;

/// The shell's key context, where the app-wide bindings (the palette, the sidebar) live.
const WORKSPACE_CONTEXT: &str = "Workspace";

/// What a screen shows in the status bar while it is the current screen: a summary
/// view on the left ("2 of 12 files staged", "23 commits") and up to two key hints on the
/// right. A screen builds it once, in [`Screen::build`]; the summary view updates itself, and
/// a screen with pages of their own (a detail, a form) gives them their status with
/// [`ScreenStatus::page`].
#[derive(Debug, Default)]
pub(crate) struct ScreenStatus {
    summary: Option<AnyView>,
    hints: Vec<StatusHint>,
    page: Option<PageStatus>,
}

/// The status of the page a screen shows, read from the screen's view at each render; `None`
/// keeps the screen's own.
#[derive(Clone)]
struct PageStatus(Rc<PageStatusFn>);

/// Reads a page's status from the screen's view.
type PageStatusFn = dyn Fn(&AnyView, &App) -> Option<ScreenStatus>;

impl std::fmt::Debug for PageStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PageStatus")
    }
}

impl ScreenStatus {
    /// No summary and no hints.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Shows `view` as the screen's summary.
    #[must_use]
    pub(crate) fn summary(mut self, view: impl Into<AnyView>) -> Self {
        self.summary = Some(view.into());
        self
    }

    /// Adds a key hint: `action`'s keycaps, then `label`. A screen has at most two; more are
    /// a bug and are left out.
    #[must_use]
    pub(crate) fn hint(mut self, action: impl Action, label: impl Into<SharedString>) -> Self {
        debug_assert!(
            self.hints.len() < MAX_STATUS_HINTS,
            "the status bar shows at most {MAX_STATUS_HINTS} hints"
        );
        if self.hints.len() < MAX_STATUS_HINTS {
            self.hints.push(StatusHint {
                action: Box::new(action),
                label: label.into(),
            });
        }
        self
    }

    /// Shows the status `page` returns instead of this one while it returns one. `page`
    /// reads the screen `V` this status belongs to, at each render: the pull request detail
    /// has its own hints and none of the list's summary.
    #[must_use]
    pub(crate) fn page<V: 'static>(
        mut self,
        page: impl Fn(&V, &App) -> Option<ScreenStatus> + 'static,
    ) -> Self {
        self.page = Some(PageStatus(Rc::new(move |view, cx| {
            let screen = view.clone().downcast::<V>().ok()?;
            page(screen.read(cx), cx)
        })));
        self
    }

    /// The status of the page `view` (the screen this status belongs to) shows, if it has
    /// one of its own.
    fn for_page(&self, view: &AnyView, cx: &App) -> Option<ScreenStatus> {
        self.page.as_ref().and_then(|page| (page.0)(view, cx))
    }
}

/// Whether the sidebar is collapsed: by the window width, unless the user chose.
#[derive(Clone, Copy, Debug, Default)]
struct SidebarState {
    /// The window is narrower than the rail breakpoint.
    narrow: bool,
    /// What the user picked with [`ToggleSidebar`]; cleared when the window crosses the
    /// breakpoint, so resizing always gives the layout that fits.
    chosen: Option<SidebarMode>,
    /// The last run's choice, made at the other width: it applies once the window is on
    /// that side of the breakpoint again (a window that opens at its floating size and is
    /// then maximized crosses it during the launch).
    remembered: Option<SidebarMode>,
}

impl SidebarState {
    /// The state of a window that is `narrow` or not, with the choice the last run
    /// remembered and whether that run's window was narrow when it was made.
    fn restored(narrow: bool, remembered: Option<(SidebarMode, bool)>) -> Self {
        let (chosen, remembered) = match remembered {
            Some((mode, at_narrow)) if at_narrow == narrow => (Some(mode), None),
            Some((mode, _)) => (None, Some(mode)),
            None => (None, None),
        };
        Self {
            narrow,
            chosen,
            remembered,
        }
    }

    fn mode(self) -> SidebarMode {
        self.chosen.unwrap_or(if self.narrow {
            SidebarMode::Rail
        } else {
            SidebarMode::Expanded
        })
    }

    fn toggle(&mut self) {
        self.chosen = Some(match self.mode() {
            SidebarMode::Expanded => SidebarMode::Rail,
            SidebarMode::Rail => SidebarMode::Expanded,
        });
        self.remembered = None;
    }

    /// Records the window's width class; returns whether it changed. A change drops the
    /// user's choice, and takes up the one the last run made at this width, if any.
    fn set_narrow(&mut self, narrow: bool) -> bool {
        let changed = self.narrow != narrow;
        if changed {
            self.narrow = narrow;
            self.chosen = self.remembered.take();
        }
        changed
    }
}

/// The open command palette and the element that had focus before it opened.
struct OpenPalette {
    palette: Entity<Palette>,
    origin: Option<FocusHandle>,
    _subscription: Subscription,
}

/// The open dialog and the element that had focus before it opened.
struct OpenDialog {
    view: AnyView,
    origin: Option<FocusHandle>,
    /// The dialog's own focus, which takes over when nothing in the window has focus.
    /// `None` for a dialog shown with [`Shell::show_dialog_view`], whose view type is
    /// unknown here.
    focus: Option<FocusHandle>,
}

/// The root view of the main window.
pub struct Shell {
    focus_handle: FocusHandle,
    screen: Screen,
    screens: Vec<(Screen, ScreenView)>,
    sidebar: SidebarState,
    titlebar_slots: BTreeMap<TitlebarSlot, AnyView>,
    status_slots: BTreeMap<StatusSlot, AnyView>,
    /// The sidebar's counts, kept so that drawing reads no badge source
    /// ([`Shell::badges_changed`]).
    badges: Vec<(Screen, Option<SidebarBadge>)>,
    palette: Option<OpenPalette>,
    dialog: Option<OpenDialog>,
    /// The sidebar's focus: the first stop of F6 (`panes`).
    sidebar_focus: FocusHandle,
    /// The sidebar row the keyboard cursor is on while the sidebar has focus; `None` starts
    /// on the current screen.
    sidebar_cursor: Option<Screen>,
    /// The scroll of the sidebar's rows, which a keyboard move of the cursor follows.
    sidebar_scroll: sidebar::SidebarScroll,
    /// The task centre's status-bar indicator and popover.
    task_indicator: Entity<TaskIndicator>,
    /// The application menu (F10), open under the palette trigger.
    app_menu: Option<Entity<Menu>>,
    /// What had focus in the last frame where no key context applied (`refocus_if_dead`).
    dead_focus: Option<FocusHandle>,
    /// The repository screen last shown for each repository, which comes back when the
    /// repository becomes active again (`route`).
    last_screens: HashMap<RepoId, Screen>,
    /// The active repository `route` last saw, to notice a switch.
    routed_repo: Option<RepoId>,
    /// The window's title as `route` last set it: "widgets — Lycoris", or "Lycoris".
    window_title: String,
    /// A repository's remembered screen waiting to become available after a switch (a GitHub
    /// screen until its remotes are read). Any explicit navigation drops it.
    pending_restore: Option<Screen>,
    /// When the window last moved or resized, on the executor's clock.
    window_changed_at: Option<Instant>,
    /// Records the window's place once it has rested (`window_changed`).
    window_rest: Option<Task<()>>,
    /// Redraws the sidebar's counts when the active repository's status changes, and routes
    /// when its remotes change (the GitHub group follows them).
    _active_repository: ActiveRepository,
    _subscriptions: Vec<Subscription>,
}

impl Shell {
    /// Builds the shell for `window`, records it as the main window in [`AppState`], and
    /// shows the screen the workspace routes to (first run until a repository is active).
    pub fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let state = AppState::global(cx);
        let workspace = state.workspace.clone();
        let sync = state.sync.clone();
        let session = state.session.clone();
        let subscriptions = vec![
            // Follow the desktop's light/dark preference while the window lives.
            cx.observe_window_appearance(window, |_, window, cx| {
                Theme::sync(window.appearance(), cx);
            }),
            // Every view reads the theme, those that reuse their last drawing too.
            cx.observe_global::<Theme>(|_, cx| cx.refresh_windows()),
            cx.observe_window_activation(window, |_, window, cx| {
                if window.is_window_active() {
                    Self::window_activated(cx);
                }
            }),
            cx.observe_window_visibility(window, move |_, visibility, _, cx| {
                let visible = visibility.is_visible();
                sync.update(cx, |sync, cx| sync.set_visible(visible, cx));
                let activity = AppState::global(cx).github.activity.clone();
                activity.update(cx, |activity, cx| activity.set_visible(visible, cx));
            }),
            cx.subscribe_in(&workspace, window, |shell, _, event, window, cx| {
                // Its rows are about the repository that was active when it opened: a branch, a
                // file or a command picked from them must not run in another one.
                if *event == WorkspaceEvent::ActiveChanged {
                    shell.close_palette(window, cx);
                }
                if matches!(
                    event,
                    WorkspaceEvent::ActiveChanged | WorkspaceEvent::RepositoriesChanged
                ) {
                    shell.route(window, cx);
                }
            }),
            // An alias changes the shown name without an event.
            cx.observe_in(&workspace, window, |shell, _, window, cx| {
                shell.update_window_title(window, cx);
            }),
            // Accounts decide whether the GitHub group exists.
            cx.observe_in(&session, window, |shell, _, window, cx| {
                shell.route(window, cx);
            }),
            cx.observe_window_bounds(window, |this, window, cx| {
                if this.sidebar.set_narrow(is_narrow(window)) {
                    if this.sidebar.chosen.is_none() {
                        ui_state::remember_sidebar(None, cx);
                    }
                    cx.notify();
                }
                this.window_changed(window, cx);
            }),
            cx.on_focus_lost(window, Self::restore_focus),
        ];
        let mut subscriptions = subscriptions;
        // The Inbox count (the inbox model notifies at every poll; the count rarely changes).
        if let Some(inbox) = screens::inbox::model(cx) {
            subscriptions.push(cx.observe(&inbox, |shell, _, cx| shell.badges_changed(cx)));
        }
        let task_indicator = task_center::install(window, cx);
        let mut shell = Self {
            focus_handle: cx.focus_handle(),
            screen: Screen::FirstRun,
            screens: Vec::new(),
            sidebar: SidebarState::restored(is_narrow(window), ui_state::sidebar_choice(cx)),
            titlebar_slots: BTreeMap::new(),
            status_slots: BTreeMap::new(),
            badges: Vec::new(),
            palette: None,
            dialog: None,
            sidebar_focus: cx.focus_handle(),
            sidebar_cursor: None,
            sidebar_scroll: sidebar::SidebarScroll::default(),
            task_indicator,
            app_menu: None,
            dead_focus: None,
            last_screens: ui_state::last_screens(cx),
            routed_repo: None,
            window_title: String::new(),
            pending_restore: None,
            window_changed_at: None,
            window_rest: None,
            _active_repository: ActiveRepository::new(
                RefreshScope::STATUS | RefreshScope::REMOTES | RefreshScope::STASHES,
                window,
                cx,
                Self::route,
            ),
            _subscriptions: subscriptions,
        };
        AppState::set_main_window(window.window_handle(), cx.weak_entity(), cx);
        shell.show(Screen::FirstRun, window, cx);
        shell.route(window, cx);
        shell
    }

    /// The window gained focus: files edited in another program apply, and repositories and
    /// the pull request refresh.
    fn window_activated(cx: &mut Context<'_, Self>) {
        keymap::reload_user_keymap(cx);
        let state = AppState::global(cx);
        let (workspace, settings, sync) = (
            state.workspace.clone(),
            state.settings.clone(),
            state.sync.clone(),
        );
        workspace.update(cx, Workspace::window_activated);
        settings.update(cx, SettingsModel::reload);
        sync.update(cx, SyncService::focus);
        let activity = AppState::global(cx).github.activity.clone();
        activity.update(cx, WindowActivity::focused);
    }

    /// Shows the screen the workspace calls for: the first-run screen while no repository is
    /// active, the home screen once one is, and the home screen when a GitHub screen stops
    /// being available (the repository lost its GitHub remote, or its account was removed).
    /// A repository that becomes active again gets back the screen it showed last (its
    /// screens keep their open item), as soon as that screen is available.
    fn route(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let active = active_repository_id(cx);
        if active != self.routed_repo {
            self.routed_repo = active;
            self.pending_restore = active.and_then(|id| self.last_screens.get(&id).copied());
        }
        if let Some(screen) = self.pending_restore
            && screen.is_available(cx)
        {
            self.pending_restore = None;
            if screen != self.screen && self.screen != Screen::Settings {
                self.show(screen, window, cx);
            }
        }
        let has_active = active.is_some();
        if has_active && self.screen == Screen::FirstRun {
            self.show(screens::home_screen(), window, cx);
        } else if !has_active && self.screen.needs_repository() {
            self.show(Screen::FirstRun, window, cx);
        } else if !self.screen.is_available(cx) {
            self.show(screens::home_screen(), window, cx);
        }
        // A switch that kept the screen showing: it is the new repository's last one too.
        self.record_screen(cx);
        self.update_window_title(window, cx);
        // The sidebar's repository section depends on the list.
        cx.notify();
        self.badges_changed(cx);
    }

    /// Names the active repository in the window's title, which taskbars, Alt+Tab and window
    /// rules read; set only when it changed.
    fn update_window_title(&mut self, window: &mut Window, cx: &App) {
        let title = window_title(cx);
        if title != self.window_title {
            window.set_window_title(&title);
            self.window_title = title;
        }
    }

    /// Remembers the screen showing as the active repository's last one, when it is a
    /// repository screen. While a remembered screen still waits to become available, what
    /// shows meanwhile is the fallback, not what the repository was left on: nothing is
    /// recorded.
    fn record_screen(&mut self, cx: &mut Context<'_, Self>) {
        if self.screen.needs_repository()
            && self.pending_restore.is_none()
            && let Some(id) = active_repository_id(cx)
        {
            self.last_screens.insert(id, self.screen);
            ui_state::remember_screen(id, self.screen, cx);
        }
    }

    /// Nothing in the window has focus: gives it to the open dialog, else the open palette,
    /// else the current screen, so shortcuts keep working. GPUI calls this only when the
    /// focus path became empty, so it never takes focus from a field or a dialog.
    fn restore_focus(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if let Some(target) = self.focus_target(cx) {
            target.focus(window, cx);
        }
    }

    /// Where focus goes when the keyboard would otherwise be dead: the open dialog, else the
    /// open palette, else the current screen.
    fn focus_target(&self, cx: &App) -> Option<FocusHandle> {
        match (&self.dialog, &self.palette) {
            (Some(open), _) => open.focus.clone(),
            (None, Some(open)) => Some(open.palette.focus_handle(cx)),
            (None, None) => self.built(self.screen).map(|view| view.focus.clone()),
        }
    }

    /// The safety net under [`Self::restore_focus`], run after every frame the shell draws.
    ///
    /// GPUI reports a lost focus only when the focus path *becomes* empty. Focus can also be
    /// handed to an element that is no longer drawn (a dialog closes and gives focus back to
    /// a view that was rebuilt meanwhile): the path was never non-empty, no event comes, and
    /// no key context applies, so every shortcut is dead. An empty context stack is that
    /// state (the shell's own `Workspace` context is on every drawn path), so the shell
    /// refocuses as `restore_focus` would.
    ///
    /// The state must last two frames: an element can take focus a frame before it is drawn
    /// (a popover is placed after its anchor), so the first dead frame only asks for another.
    /// When the dead element is the target itself (a screen whose focus handle its current
    /// page does not draw), focus goes to the shell's own handle, which is always
    /// drawn, so at least the window-wide shortcuts work.
    fn refocus_if_dead(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !window.context_stack().is_empty() {
            self.dead_focus = None;
            return;
        }
        // Nothing focused at all is a lost focus, which `restore_focus` handles.
        let Some(focused) = window.focused(cx) else {
            self.dead_focus = None;
            return;
        };
        if self.dead_focus.as_ref() != Some(&focused) {
            self.dead_focus = Some(focused);
            window.refresh();
            return;
        }
        self.dead_focus = None;
        let fallback = match self.focus_target(cx) {
            Some(target) if target != focused => target,
            _ => self.focus_handle.clone(),
        };
        if fallback != focused {
            fallback.focus(window, cx);
        }
    }

    /// The screen the sheet shows.
    pub fn screen(&self) -> Screen {
        self.screen
    }

    /// The view of `screen`, once it has been visited (downcast it to the screen's type).
    pub fn screen_view(&self, screen: Screen) -> Option<AnyView> {
        self.built(screen).map(|view| view.view.clone())
    }

    /// `screen` as built, once it has been visited.
    fn built(&self, screen: Screen) -> Option<&ScreenView> {
        self.screens
            .iter()
            .find(|(built, _)| *built == screen)
            .map(|(_, view)| view)
    }

    /// Shows `screen` in the sheet and focuses it, building its view on the first visit. A
    /// screen that is not available ([`Screen::is_available`]: a repository screen while no
    /// repository is active, a GitHub screen without a GitHub remote and an account) is not
    /// shown (the request is ignored): it would have nothing to show.
    pub fn navigate(&mut self, screen: Screen, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.pending_restore = None;
        self.show(screen, window, cx);
    }

    /// [`Self::navigate`] without dropping a pending restore: what routing shows. Remembers a
    /// repository screen as the active repository's last one.
    fn show(&mut self, screen: Screen, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !screen.is_available(cx) {
            tracing::debug!(?screen, "screen unavailable; staying on the current screen");
            return;
        }
        if self.built(screen).is_none() {
            let view = screen.build(window, cx);
            self.screens.push((screen, view));
        }
        self.screen = screen;
        self.record_screen(cx);
        if let Some(view) = self.built(screen) {
            view.focus.focus(window, cx);
        }
        cx.notify();
    }

    /// How the sidebar is drawn right now.
    pub fn sidebar_mode(&self) -> SidebarMode {
        self.sidebar.mode()
    }

    /// The count the sidebar draws after `screen`, as the shell last read it.
    pub fn shown_badge(&self, screen: Screen) -> Option<SidebarBadge> {
        self.badges
            .iter()
            .find_map(|(shown, badge)| (*shown == screen).then_some(*badge).flatten())
    }

    /// Puts `view` into a title-bar slot, or empties it with `None`.
    pub fn set_titlebar_slot(
        &mut self,
        slot: TitlebarSlot,
        view: Option<AnyView>,
        cx: &mut Context<'_, Self>,
    ) {
        match view {
            Some(view) => self.titlebar_slots.insert(slot, view),
            None => self.titlebar_slots.remove(&slot),
        };
        cx.notify();
    }

    /// Puts `view` into a status-bar slot, or empties it with `None`.
    pub fn set_status_slot(
        &mut self,
        slot: StatusSlot,
        view: Option<AnyView>,
        cx: &mut Context<'_, Self>,
    ) {
        match view {
            Some(view) => self.status_slots.insert(slot, view),
            None => self.status_slots.remove(&slot),
        };
        cx.notify();
    }

    /// The task centre's indicator, which owns its popover.
    pub fn task_indicator(&self) -> &Entity<TaskIndicator> {
        &self.task_indicator
    }

    /// The open command palette, if any.
    pub fn palette(&self) -> Option<&Entity<Palette>> {
        self.palette.as_ref().map(|open| &open.palette)
    }

    /// Opens the command palette for the focused element, or closes it when it is open. Does
    /// nothing while a dialog is open.
    pub fn toggle_palette(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.toggle_palette_mode(Mode::Commands, window, cx);
    }

    /// Opens the palette in `mode` for the focused element; closes it when it is open in that
    /// mode, and switches it to `mode` when it is open in the other. Does nothing while a
    /// dialog is open.
    pub fn toggle_palette_mode(
        &mut self,
        mode: Mode,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        // A dialog is modal: it is finished or cancelled before anything else runs.
        if self.dialog.is_some() {
            return;
        }
        if let Some(open) = &self.palette {
            if open.palette.read(cx).mode() == mode {
                self.close_palette(window, cx);
            } else {
                open.palette
                    .update(cx, |palette, cx| palette.set_mode(mode, cx));
            }
            return;
        }
        let origin = window.focused(cx);
        let palette = cx.new(|cx| Palette::new(mode, origin.clone(), window, cx));
        let subscription = cx.subscribe_in(&palette, window, Self::on_palette_event);
        self.palette = Some(OpenPalette {
            palette,
            origin,
            _subscription: subscription,
        });
        cx.notify();
    }

    /// Closes the palette and gives focus back to where it was. Returns that element.
    fn close_palette(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Option<FocusHandle> {
        let open = self.palette.take()?;
        if let Some(origin) = &open.origin {
            origin.focus(window, cx);
        }
        cx.notify();
        open.origin
    }

    fn on_palette_event(
        &mut self,
        _: &Entity<Palette>,
        event: &PaletteEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        match event {
            PaletteEvent::Dismissed => {
                self.close_palette(window, cx);
            }
            PaletteEvent::Run(choice) => {
                let origin = self.close_palette(window, cx);
                let action: Option<Box<dyn Action>> = match &choice.item {
                    Item::Command { index, .. } => {
                        let action = cx
                            .try_global::<CommandRegistry>()
                            .and_then(|registry| registry.command(*index))
                            .map(|command| command.action.boxed_clone());
                        if let Some(action) = &action {
                            cx.update_global::<CommandRegistry, _>(|registry, _| {
                                registry.record_run(action.as_ref());
                            });
                        }
                        action
                    }
                    Item::Line { line, .. } => Some(Box::new(GoToLine { line: *line })),
                    _ => None,
                };
                let choice = choice.clone();
                // Run from the element that had focus, so a command behaves exactly as its
                // shortcut would there. Deferred until this update ends: the shell itself may
                // handle the action.
                window.defer(cx, move |window, cx| match (action, origin) {
                    (Some(action), Some(origin)) => {
                        origin.dispatch_action(action.as_ref(), window, cx);
                    }
                    (Some(action), None) => window.dispatch_action(action, cx),
                    (None, origin) => {
                        item::perform(&choice.item, choice.action, origin.as_ref(), window, cx);
                    }
                });
            }
        }
    }

    fn on_toggle_palette(
        &mut self,
        _: &palette::Toggle,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.toggle_palette(window, cx);
    }

    fn on_toggle_goto(
        &mut self,
        _: &goto::Toggle,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.toggle_palette_mode(Mode::GoTo, window, cx);
    }

    /// Opens the application menu under the palette trigger, or closes it.
    fn on_application_menu(
        &mut self,
        _: &ApplicationMenu,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if let Some(menu) = self.app_menu.take() {
            menu.update(cx, |menu, cx| menu.dismiss(window, cx));
            cx.notify();
            return;
        }
        if self.dialog.is_some() {
            return;
        }
        if self.palette.is_some() {
            self.close_palette(window, cx);
        }
        let menu = app_menu::build(window, cx);
        cx.subscribe(&menu, |shell, _, _: &DismissEvent, cx| {
            shell.app_menu = None;
            cx.notify();
        })
        .detach();
        self.app_menu = Some(menu);
        cx.notify();
    }

    /// The open application menu, if any.
    pub fn app_menu(&self) -> Option<&Entity<Menu>> {
        self.app_menu.as_ref()
    }

    fn on_show_tasks(
        &mut self,
        _: &task_center::Show,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.task_indicator
            .update(cx, |indicator, cx| indicator.toggle(window, cx));
    }

    fn toggle_sidebar(&mut self, _: &ToggleSidebar, _: &mut Window, cx: &mut Context<'_, Self>) {
        self.sidebar.toggle();
        ui_state::remember_sidebar(Some((self.sidebar.mode(), self.sidebar.narrow)), cx);
        cx.notify();
    }

    /// The window moved or resized: its place is recorded once it has rested for
    /// [`ui_state::WINDOW_REST`]. One timer runs while the window keeps changing (it sleeps
    /// again for the rest), and the window is read only when it fires, so a drag costs
    /// neither a timer per event nor a write.
    fn window_changed(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.window_changed_at = Some(cx.background_executor().now());
        if self.window_rest.is_some() {
            return;
        }
        self.window_rest = Some(cx.spawn_in(window, async move |this, cx| {
            let mut wait = ui_state::WINDOW_REST;
            loop {
                cx.background_executor().timer(wait).await;
                let rest = this.update_in(cx, |this, window, cx| {
                    let now = cx.background_executor().now();
                    let idle = this.window_changed_at.map_or(ui_state::WINDOW_REST, |at| {
                        now.saturating_duration_since(at)
                    });
                    if let Some(rest) = ui_state::WINDOW_REST
                        .checked_sub(idle)
                        .filter(|rest| !rest.is_zero())
                    {
                        return Some(rest);
                    }
                    this.window_rest = None;
                    ui_state::remember_window(window, cx);
                    None
                });
                match rest {
                    Ok(Some(rest)) => wait = rest,
                    Ok(None) | Err(_) => return,
                }
            }
        }));
    }

    fn refresh(_: &mut Self, _: &Refresh, _: &mut Window, cx: &mut Context<'_, Self>) {
        let active = AppState::global(cx).workspace.read(cx).active(cx).cloned();
        if let Some(model) = active {
            model.update(cx, |model, cx| model.refresh(RefreshScope::ALL, cx));
        }
    }
}

/// The current toast, anchored 16 px above the status bar at the sheet's left edge. Hovering
/// it pauses its timer.
fn toast_layer(cx: &mut Context<'_, Shell>) -> Option<AnyElement> {
    let notices = AppState::global(cx).notices.clone();
    let notice = notices.read(cx).current_toast()?.clone();
    let id = notice.id;
    Some(
        div()
            .id("toast-layer")
            .debug_selector(|| "toast".into())
            .absolute()
            .bottom_4()
            .left_4()
            .on_hover(move |hovered, _, cx| {
                notices.update(cx, |notices, cx| {
                    notices.set_toast_hovered(id, *hovered, cx);
                });
            })
            .child(notices::toast(&notice))
            .into_any_element(),
    )
}

/// The window's title: the active repository's shown name (its alias, else its folder) and
/// the app's, or the app's alone without one.
fn window_title(cx: &App) -> String {
    let workspace = AppState::global(cx).workspace.read(cx);
    workspace.active(cx).map_or_else(
        || "Lycoris".to_owned(),
        |model| format!("{} — Lycoris", workspace.display_name(model.read(cx))),
    )
}

/// Whether the workspace has an active repository.
fn active_repository_id(cx: &App) -> Option<RepoId> {
    let workspace = AppState::global(cx).workspace.read(cx);
    workspace.active(cx).map(|model| model.read(cx).id)
}

/// Whether `window` is narrower than the breakpoint where the sidebar becomes the rail.
fn is_narrow(window: &Window) -> bool {
    window.viewport_size().width < metrics::SIDEBAR_RAIL_BREAKPOINT
}

impl std::fmt::Debug for Shell {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shell")
            .field("screen", &self.screen)
            .field("sidebar", &self.sidebar.mode())
            .finish_non_exhaustive()
    }
}

impl Focusable for Shell {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Shell {
    /// Reads every sidebar count again and redraws the window when one differs from the
    /// counts the sidebar shows. Badge sources call this after their counts may have changed
    /// (a poll's answer, a refresh); the shell calls it when the active repository, the
    /// accounts or the inbox change.
    ///
    /// The sidebar draws only the counts kept here, never reading a source while drawing: GPUI
    /// redraws a window whenever an entity read during its last draw notifies, and the GitHub
    /// sources notify at every poll's start and answer. So an idle poll that changes no count
    /// draws nothing.
    pub fn badges_changed(&mut self, cx: &mut Context<'_, Self>) {
        let badges = sidebar::badges(cx);
        if badges != self.badges {
            self.badges = badges;
            cx.notify();
        }
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let current = self.built(self.screen);
        let sheet_view = current.map(|view| view.view.clone());
        let page_status = current.and_then(|view| view.status.for_page(&view.view, cx));
        let status = page_status.as_ref().or(current.map(|view| &view.status));
        let active_repo = AppState::global(cx)
            .workspace
            .read(cx)
            .active(cx)
            .map(|model| model.read(cx).id);

        let titlebar = titlebar::render(&self.titlebar_slots, self.app_menu.clone(), window, cx);
        let cursor = self.sidebar_cursor(window, cx);
        let sidebar = div()
            .id("sidebar-focus")
            .key_context("Sidebar Menu")
            .track_focus(&self.sidebar_focus)
            .on_action(cx.listener(Self::on_sidebar_next))
            .on_action(cx.listener(Self::on_sidebar_previous))
            .on_action(cx.listener(Self::on_sidebar_first))
            .on_action(cx.listener(Self::on_sidebar_last))
            .on_action(cx.listener(Self::on_sidebar_confirm))
            .flex()
            .child(sidebar::render(
                self.sidebar.mode(),
                self.screen,
                cursor,
                &self.badges.clone(),
                &self.sidebar_scroll.clone(),
                cx,
            ));
        let status_bar = status_bar::render(status, &self.status_slots, window, cx);
        let toggle_sidebar = cx.listener(Self::toggle_sidebar);
        let toggle_palette = cx.listener(Self::on_toggle_palette);
        let refresh = cx.listener(Self::refresh);
        let palette = self.palette.as_ref().map(|open| open.palette.clone());
        let dialog = self.dialog.as_ref().map(|open| open.view.clone());
        let toast = toast_layer(cx);
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = &theme.typography;
        let content = div()
            .id("shell")
            .key_context(WORKSPACE_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(toggle_sidebar)
            .on_action(toggle_palette)
            .on_action(cx.listener(Self::on_toggle_goto))
            .on_action(cx.listener(Self::on_show_tasks))
            .on_action(cx.listener(Self::on_application_menu))
            .on_action(|_: &ToggleFullScreen, window, _| window.toggle_fullscreen())
            .on_action(refresh)
            .on_action(cx.listener(Self::on_next_pane))
            .on_action(cx.listener(Self::on_previous_pane))
            .on_action(cx.listener(Self::on_grow_pane))
            .on_action(cx.listener(Self::on_shrink_pane))
            // The mouse's back and forward buttons walk the navigation history.
            .on_mouse_down(
                gpui::MouseButton::Navigate(gpui::NavigationDirection::Back),
                |_, _, cx| {
                    crate::navigation::mouse_button(crate::navigation::Direction::Back, cx);
                },
            )
            .on_mouse_down(
                gpui::MouseButton::Navigate(gpui::NavigationDirection::Forward),
                |_, _, cx| {
                    crate::navigation::mouse_button(crate::navigation::Direction::Forward, cx);
                },
            )
            // A pointer press ends keyboard pane navigation: pane focus rings hide.
            .capture_any_mouse_down(|_, _, cx| panes::set_keyboard_navigation(false, cx))
            // Folders dropped anywhere on the window are added.
            .on_drop(|paths: &ExternalPaths, _, cx| {
                repositories::add_dropped(paths.paths().to_vec(), cx);
            })
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .font_family(typography.ui_family.clone())
            .font_features(Typography::ui_features())
            .type_style(typography.md())
            .text_color(colors.text_primary)
            .bg(colors.bg_app)
            .child(titlebar)
            .child(
                div().flex().flex_1().min_h_0().child(sidebar).child(
                    div()
                        .debug_selector(|| "sheet".into())
                        .relative()
                        .flex_1()
                        .min_w_0()
                        .mr(metrics::SHEET_MARGIN)
                        // Set off the desk by its fill alone, with a soft contact shadow on
                        // light: no outline.
                        .bg(colors.bg_panel)
                        .shadow(lycoris_theme::sheet_shadow(cx.theme().appearance))
                        .rounded(metrics::RADIUS_SHEET)
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .child(notices::Banners::new(active_repo))
                        .child(
                            div()
                                .relative()
                                .flex_1()
                                .min_h_0()
                                .children(sheet_view),
                        )
                        .children(toast)
                        .child(sheet_corners(
                            colors.bg_app,
                            &lycoris_theme::sheet_shadow(cx.theme().appearance),
                        )),
                ),
            )
            .child(status_bar)
            // The dialog draws its own scrim over this whole element, deferred above the
            // regions.
            .children(dialog)
            // The hover card of a reference in a text, placed in window coordinates.
            .children(crate::hovercards::overlay(cx))
            .when_some(palette, |shell, palette| {
                // Painted above everything, centred on the window; no scrim.
                shell.child(
                    deferred(
                        div()
                            .absolute()
                            .top(metrics::PALETTE_TOP)
                            .left_0()
                            .w_full()
                            .flex()
                            .justify_center()
                            .child(palette),
                    )
                    .with_priority(1),
                )
            });
        // Checked once this frame is the rendered one, whose dispatch tree it reads.
        let shell = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            // The shell outlives every frame it draws; a failed upgrade means the window
            // closed, and there is nothing left to focus.
            shell
                .update(cx, |shell, cx| shell.refocus_if_dead(window, cx))
                .ok();
        });
        window_frame::render(content, window, cx)
    }
}

/// The desk painted over the sheet's four corners outside its rounded outline, after the
/// sheet's content. GPUI clips children to the sheet's rectangle, not to its rounded
/// corners, so a screen that fills its own background (most do, in the sheet's colour)
/// would otherwise square every corner off. Painting here keeps the corners round on every
/// screen without each one matching the radius.
///
/// - **The contact shadow.** On light the sheet casts a soft shadow one pixel down
///   (`sheet_shadow`), which shows in the bottom corners' wedges as it does below the
///   bottom edge. A wedge painted the flat desk would erase it there, so the bottom wedges
///   are the desk under `shadows` at `WEDGE_SHADOW` of their strength: the shadow's mean
///   over a wedge, within a few levels of it everywhere in one. The top wedges, which the
///   downward shadow barely reaches, are the plain desk.
/// - **An opaque desk.** The wedges are the desk's colour, so they only vanish into it while
///   the window is opaque. A translucent or blurred window background (none exists today:
///   no `WindowBackgroundAppearance` is set anywhere) would show them as four tinted
///   corners; such a mode needs the screens to stop filling the sheet's rectangle instead.
fn sheet_corners(desk: gpui::Hsla, shadows: &[gpui::BoxShadow]) -> impl IntoElement {
    /// The share of the sheet's shadow strength the bottom wedges carry (see above).
    const WEDGE_SHADOW: f32 = 0.2;
    let shadowed = shadows.iter().fold(desk, |under, shadow| {
        under.blend(shadow.color.opacity(WEDGE_SHADOW))
    });
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let radius = metrics::RADIUS_SHEET;
            let corners = [
                (bounds.origin, (1., 1.), desk),
                (bounds.top_right(), (-1., 1.), desk),
                (bounds.bottom_left(), (1., -1.), shadowed),
                (bounds.bottom_right(), (-1., -1.), shadowed),
            ];
            for (corner, direction, color) in corners {
                match corner_wedge(corner, direction, radius) {
                    Ok(path) => window.paint_path(path, color),
                    Err(error) => tracing::debug!(%error, "cannot build a sheet corner"),
                }
            }
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// The region between the corner `corner` of a rectangle and its rounded outline of
/// `radius`; `direction` points from the corner into the rectangle along each axis.
fn corner_wedge(
    corner: Point<Pixels>,
    (dx, dy): (f32, f32),
    radius: Pixels,
) -> Result<gpui::Path, impl std::fmt::Display> {
    /// How far a cubic's control points sit along the tangents to draw a quarter circle.
    const QUARTER_CIRCLE: f32 = 0.552_284_8;
    let at =
        |along_x: Pixels, along_y: Pixels| point(corner.x + along_x * dx, corner.y + along_y * dy);
    let zero = Pixels::ZERO;
    let mut path = PathBuilder::fill();
    path.move_to(corner);
    path.line_to(at(radius, zero));
    path.cubic_bezier_to(
        at(zero, radius),
        at(radius * (1. - QUARTER_CIRCLE), zero),
        at(zero, radius * (1. - QUARTER_CIRCLE)),
    );
    path.close();
    path.build()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidebar_follows_the_width_until_the_user_chooses() {
        let mut state = SidebarState::default();
        assert_eq!(state.mode(), SidebarMode::Expanded);
        assert!(state.set_narrow(true));
        assert_eq!(state.mode(), SidebarMode::Rail);

        state.toggle();
        assert_eq!(
            state.mode(),
            SidebarMode::Expanded,
            "the user can expand a narrow window"
        );
        assert!(
            !state.set_narrow(true),
            "same width class: the choice stays"
        );
        assert_eq!(state.mode(), SidebarMode::Expanded);

        assert!(state.set_narrow(false), "crossing the breakpoint");
        assert_eq!(state.mode(), SidebarMode::Expanded);
        state.toggle();
        assert_eq!(state.mode(), SidebarMode::Rail);
        assert!(state.set_narrow(true));
        assert!(state.set_narrow(false));
        assert_eq!(
            state.mode(),
            SidebarMode::Expanded,
            "the choice resets at the breakpoint"
        );
    }
}
