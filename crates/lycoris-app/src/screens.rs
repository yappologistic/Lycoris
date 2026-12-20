//! Screens: the destinations the sheet can show, and how each one is built.
//!
//! Adding a screen means adding, in one change: a [`Screen`] variant and its place in
//! [`Screen::ALL`], its arms in [`Screen::build`] and [`Screen::sidebar_entry`] (and in
//! [`Screen::sidebar_badge`] when its row counts something), its module under `screens/`
//! with its `init` called from [`init`], its palette command, and its key binding. A variant
//! exists only once its screen does.
//!
//! A screen's status-bar summary and key hints are declared in its [`Screen::build`] arm
//! ([`ScreenStatus`]); the shell shows only the current screen's. A sidebar row's count comes
//! from [`Screen::sidebar_badge`], read from the active repository's snapshot while the
//! sidebar draws.
//!
//! # Routing
//!
//! The shell shows [`Screen::FirstRun`] while no repository is active and [`home_screen`]
//! once one is. Repository screens ([`Screen::needs_repository`]) are hidden from the sidebar
//! and cannot be navigated to while no repository is active. GitHub screens
//! ([`Screen::needs_github`]) also need the active repository to have a GitHub remote whose
//! host has an account ([`active_github_repository`]); [`Screen::is_available`] is the one
//! check the sidebar and the shell's navigation both use.

pub mod actions;
pub mod branches;
pub mod changes;
// The Code screen (files at a revision).
pub mod code;
mod first_run;
pub mod history;
pub mod inbox;
pub mod issues;
pub mod pull_requests;
pub mod releases;
pub mod settings;
pub mod stashes;

use gpui::{AnyView, App, AppContext as _, FocusHandle, SharedString, Window};
use lycoris_assets::IconName;
use lycoris_git::RemoteRepo;

pub use first_run::FirstRun;

use crate::AppState;
use crate::shell::ScreenStatus;

/// How a pull request or issue detail came to show. GitHub is asked "on
/// open": an open by the user asks once even for a kept detail (a conditional read, so one
/// 304 when nothing changed), while navigation bringing a kept detail back asks only once
/// its answer is older than the detail poll, as focus does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Opening {
    /// The user opened it: a list row, a link, an Inbox notification, the command line.
    ByUser,
    /// Navigation brought it back: Back, Forward, a repository switch, a cancelled sheet,
    /// a commit shown inside it.
    Restored,
}

/// Registers every screen's actions, commands and notice handlers. Called from
/// [`crate::init`] before the keymap loads.
pub(crate) fn init(cx: &mut App) {
    // Screen modules append `<name>::init(cx);` here.
    stashes::init(cx);
    settings::init(cx);
    changes::init(cx);
    history::init(cx);
    branches::init(cx);
    pull_requests::init(cx);
    issues::init(cx);
    inbox::init(cx);
    actions::init(cx);
}

/// The screen an active repository opens on.
pub fn home_screen() -> Screen {
    Screen::Changes
}

/// A destination of the main window's sheet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Screen {
    /// Shown while no repository has been added.
    FirstRun,
    /// The stash list and the selected stash's diff.
    Stashes,
    /// Settings.
    Settings,
    /// The working tree's changes, staging and the commit composer.
    Changes,
    /// The commit history and the selected commit's details.
    History,
    /// Branches and tags, with the selected one's details and actions.
    Branches,
    /// The active repository's pull requests.
    PullRequests,
    /// The active repository's issues, one issue, and the new-issue sheet.
    Issues,
    /// Every account's GitHub notifications.
    Inbox,
    /// The active repository's workflow runs, one run's jobs and logs.
    Actions,
    /// Issues and pull requests across repositories, by a search query.
    Search,
    /// The active repository's files at a revision: tree, file viewer, README.
    Code,
    /// The active repository's releases on GitHub.
    Releases,
}

impl Screen {
    /// Every screen, in the order they were added. The sidebar sorts its rows by
    /// [`SidebarEntry::rank`], not by this order, so a new screen goes at the end.
    pub const ALL: &[Screen] = &[
        Screen::FirstRun,
        Screen::Stashes,
        Screen::Settings,
        Screen::Changes,
        Screen::History,
        Screen::Branches,
        Screen::PullRequests,
        Screen::Issues,
        Screen::Inbox,
        Screen::Actions,
        Screen::Search,
        Screen::Code,
        Screen::Releases,
    ];

    /// The sidebar row for this screen, or `None` for screens reached another way.
    pub fn sidebar_entry(self) -> Option<SidebarEntry> {
        match self {
            Self::FirstRun => None,
            Self::Stashes => Some(SidebarEntry {
                group: SidebarGroup::Repository,
                icon: IconName::Archive,
                label: "Stashes".into(),
                rank: 40,
            }),
            Self::Settings => Some(SidebarEntry {
                group: SidebarGroup::Footer,
                icon: IconName::Settings,
                label: "Settings".into(),
                rank: 90,
            }),
            Self::Changes => Some(SidebarEntry {
                group: SidebarGroup::Repository,
                icon: IconName::FileDiff,
                label: "Changes".into(),
                rank: 10,
            }),
            Self::History => Some(SidebarEntry {
                group: SidebarGroup::Repository,
                icon: IconName::History,
                label: "History".into(),
                rank: 20,
            }),
            Self::Branches => Some(SidebarEntry {
                group: SidebarGroup::Repository,
                icon: IconName::GitBranch,
                label: "Branches".into(),
                rank: 30,
            }),
            Self::PullRequests => Some(SidebarEntry {
                group: SidebarGroup::GitHub,
                icon: IconName::GitPullRequest,
                label: "Pull requests".into(),
                rank: 50,
            }),
            Self::Issues => Some(SidebarEntry {
                group: SidebarGroup::GitHub,
                icon: IconName::CircleDot,
                label: "Issues".into(),
                rank: 60,
            }),
            Self::Inbox => Some(SidebarEntry {
                group: SidebarGroup::Top,
                icon: IconName::Inbox,
                label: "Inbox".into(),
                rank: 5,
            }),
            Self::Actions => Some(SidebarEntry {
                group: SidebarGroup::GitHub,
                icon: IconName::CirclePlay,
                label: "Actions".into(),
                rank: 70,
            }),
            // After Actions; no Ctrl+digit (the palette's "Show releases").
            Self::Releases => Some(SidebarEntry {
                group: SidebarGroup::GitHub,
                icon: IconName::Tag,
                label: "Releases".into(),
                rank: 75,
            }),
            // Under the Inbox: global, like it.
            Self::Search => Some(SidebarEntry {
                group: SidebarGroup::Top,
                icon: IconName::Search,
                label: "Search".into(),
                rank: 7,
            }),
            // In the Repository group, not the GitHub group: browsing needs only the clone.
            Self::Code => Some(SidebarEntry {
                group: SidebarGroup::Repository,
                icon: IconName::Folder,
                label: "Code".into(),
                rank: 45,
            }),
        }
    }

    /// Whether the screen shows the active repository, so it exists only while one is active:
    /// the screens of the sidebar's Repository and GitHub groups.
    pub fn needs_repository(self) -> bool {
        self.sidebar_entry().is_some_and(|entry| {
            matches!(entry.group, SidebarGroup::Repository | SidebarGroup::GitHub)
        })
    }

    /// Whether the screen shows the active repository's GitHub repository, so it exists only
    /// while [`active_github_repository`] has one: the screens of the sidebar's GitHub group.
    pub fn needs_github(self) -> bool {
        self.sidebar_entry()
            .is_some_and(|entry| entry.group == SidebarGroup::GitHub)
    }

    /// Whether the screen has something to show right now: a repository screen needs an
    /// active repository, a GitHub screen also needs [`active_github_repository`]. The sidebar
    /// lists only available screens and the shell navigates only to them.
    pub fn is_available(self, cx: &App) -> bool {
        if self.needs_github() {
            active_github_repository(cx).is_some()
        } else if self.needs_repository() {
            AppState::global(cx).workspace.read(cx).active(cx).is_some()
        } else {
            true
        }
    }

    /// The count at the end of this screen's sidebar row, or `None` for no count. Read from
    /// the active repository's last snapshot while the sidebar draws, so it costs no git call.
    pub fn sidebar_badge(self, cx: &App) -> Option<SidebarBadge> {
        match self {
            Self::Changes => {
                let model = AppState::global(cx).workspace.read(cx).active(cx)?;
                let status = &model.read(cx).snapshot()?.status;
                Some(SidebarBadge {
                    count: status.entries.len(),
                    alert: status.entries.iter().any(|entry| entry.conflict.is_some()),
                })
            }
            // A stash made on a branch switch ("Stash changes") would be easy to forget.
            Self::Stashes => {
                let model = AppState::global(cx).workspace.read(cx).active(cx)?;
                Some(SidebarBadge {
                    count: model.read(cx).snapshot()?.stashes.len(),
                    alert: false,
                })
            }
            Self::PullRequests => pull_requests::sidebar_badge(cx),
            Self::Actions => actions::sidebar_badge(cx),
            Self::Inbox => Some(SidebarBadge {
                count: inbox::unread_count(cx),
                alert: false,
            }),
            Self::FirstRun
            | Self::Settings
            | Self::History
            | Self::Branches
            | Self::Issues
            | Self::Search
            | Self::Code
            | Self::Releases => None,
        }
    }

    /// Creates this screen's view. The shell calls it the first time the screen is visited
    /// and keeps the view while the window lives, so scroll and selection survive switching.
    pub(crate) fn build(self, window: &mut Window, cx: &mut App) -> ScreenView {
        match self {
            Self::FirstRun => {
                let status = first_run::status(cx);
                ScreenView::new(cx.new(|cx| FirstRun::new(window, cx)), cx).status(status)
            }
            Self::Stashes => {
                ScreenView::new(cx.new(|cx| stashes::StashesScreen::new(window, cx)), cx)
            }
            Self::Settings => {
                let status = settings::status(cx);
                ScreenView::new(cx.new(|cx| settings::SettingsScreen::new(window, cx)), cx)
                    .status(status)
            }
            Self::Changes => {
                let screen = cx.new(|cx| changes::Changes::new(window, cx));
                let status = screen.read(cx).status();
                ScreenView::new(screen, cx).status(status)
            }
            Self::History => {
                let screen = cx.new(|cx| history::HistoryScreen::new(window, cx));
                let status = screen.read(cx).status();
                ScreenView::new(screen, cx).status(status)
            }
            Self::Branches => {
                let screen = cx.new(|cx| branches::BranchesScreen::new(window, cx));
                let status = screen.read(cx).status();
                ScreenView::new(screen, cx).status(status)
            }
            Self::PullRequests => {
                let screen = cx.new(|cx| pull_requests::PullRequestsScreen::new(window, cx));
                let status = screen.read(cx).status(cx);
                ScreenView::new(screen, cx).status(status)
            }
            Self::Issues => {
                let screen = cx.new(|cx| issues::IssuesScreen::new(window, cx));
                let status = screen.read(cx).status();
                ScreenView::new(screen, cx).status(status)
            }
            Self::Inbox => ScreenView::new(cx.new(|cx| inbox::InboxScreen::new(window, cx)), cx)
                .status(inbox::status()),
            Self::Actions => {
                ScreenView::new(cx.new(|cx| actions::ActionsScreen::new(window, cx)), cx)
                    .status(actions::status())
            }
            Self::Search => ScreenView::new(
                cx.new(|cx| crate::search::SearchScreen::new(window, cx)),
                cx,
            )
            .status(crate::search::status()),
            Self::Code => ScreenView::new(cx.new(|cx| code::CodeScreen::new(window, cx)), cx)
                .status(code::CodeScreen::status()),
            Self::Releases => {
                ScreenView::new(cx.new(|cx| releases::ReleasesScreen::new(window, cx)), cx)
                    .status(releases::status())
            }
        }
    }
}

/// The GitHub repository the active repository belongs to ([`lycoris_state::github_remote`]),
/// when the session has an account for its host, signed in or not (a signed-out account's
/// screens offer to sign in again). `None` without an active repository, before its remotes
/// have been read, without a GitHub remote, or without an account for the remote's host.
pub fn active_github_repository(cx: &App) -> Option<RemoteRepo> {
    let state = AppState::global(cx);
    let model = state.workspace.read(cx).active(cx)?;
    let remote = lycoris_state::github_remote(&model.read(cx).snapshot()?.remotes)?;
    state
        .session
        .read(cx)
        .account_for_host(&remote.host)
        .is_some()
        .then_some(remote)
}

/// A screen's row in the sidebar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SidebarEntry {
    /// The group the row sits in.
    pub group: SidebarGroup,
    /// The row's icon, also the only thing the rail shows.
    pub icon: IconName,
    /// The row's label, the rail's tooltip.
    pub label: SharedString,
    /// The row's position in its group, smallest first: Inbox 5, Search 7 (`Top`); Changes 10, History
    /// 20, Branches 30, Stashes 40, Code 45 (`Repository`); Pull requests 50, Issues 60, Actions 70,
    /// Releases 75 (`GitHub`); Settings 90 (`Footer`).
    pub rank: u16,
}

/// The trailing count of a sidebar row ("Changes 12").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SidebarBadge {
    /// The number shown; zero shows nothing.
    pub count: usize,
    /// Something behind the count needs attention (conflicted files): a danger dot.
    pub alert: bool,
}

/// The sidebar groups, top to bottom.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidebarGroup {
    /// Inbox: global, at the top above the repository list, with no label. Always shown;
    /// its screens handle having no account themselves (a sign-in empty state).
    Top,
    /// Changes, History, Branches, Stashes, Code: under the "Repository" label, while a repository
    /// is active.
    Repository,
    /// Pull requests, Issues, Actions, Releases: under the "GitHub" label, while the active repository
    /// has a GitHub remote with an account for its host ([`active_github_repository`]).
    GitHub,
    /// Settings: pinned to the bottom.
    Footer,
}

/// A built screen: its view, the handle that receives focus when the screen is shown, and
/// what it shows in the status bar while it is current.
pub(crate) struct ScreenView {
    pub(crate) view: AnyView,
    pub(crate) focus: FocusHandle,
    pub(crate) status: ScreenStatus,
}

impl ScreenView {
    fn new<V: gpui::Render + gpui::Focusable>(entity: gpui::Entity<V>, cx: &App) -> Self {
        let focus = entity.read(cx).focus_handle(cx);
        Self {
            view: entity.into(),
            focus,
            status: ScreenStatus::new(),
        }
    }

    fn status(mut self, status: ScreenStatus) -> Self {
        self.status = status;
        self
    }
}

impl std::fmt::Debug for ScreenView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScreenView").finish_non_exhaustive()
    }
}
