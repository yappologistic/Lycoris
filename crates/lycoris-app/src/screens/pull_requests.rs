//! The Pull requests screen: the active repository's pull requests by
//! tab and filter, and the row and list pieces the dashboard shares.
//!
//! - [`PullRequestsScreen`]: the screen view, holding the list.
//! - `list/view.rs` ([`PullRequestList`]): tabs, the filter with qualifier completion, the
//!   virtualized rows and their states.
//! - `list/row.rs` ([`PullRequestRow`]): one row, also the dashboard's.
//! - `list/feed.rs`: the rows of a list scope with its later pages and unread markers.
//! - `list/filter.rs`, `list/states.rs`: the filter's language and the list's states.
//! - `warm.rs`: reads every GitHub list screen's cached first page ahead, [`WARM_DELAY`]
//!   after the window opens ([`warmed_repository`]).
//!
//! Ctrl+3 shows the screen from anywhere (`Workspace`). In the list (`PullRequestList`) Enter
//! opens the selected pull request, Ctrl+Enter checks it out, `/` and Ctrl+F go to the
//! filter; in the filter (`PullRequestFilter`) Tab accepts a completion and ↑/↓ move through
//! the completions, or the rows when none show. Ctrl+Tab and Ctrl+Shift+Tab move between the
//! tabs from either.

/// The list and the pieces the dashboard shares. Declared here so its files stay under
/// `list/`.
pub(crate) mod list {
    pub(crate) mod actions;
    pub(crate) mod badge;
    pub(crate) mod feed;
    pub(crate) mod filter;
    pub(crate) mod filter_bar;
    pub(crate) mod row;
    pub(crate) mod states;
    pub(crate) mod view;
}
pub mod detail;
mod warm;

use std::rc::Rc;

use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, Styled as _, Subscription, Window, div,
};
use lycoris_git::RemoteRepo;

pub use list::actions::{Checkout, Filter, NextTab, Open, PreviousTab, PullRequests};
pub use list::filter_bar::MenuId as FilterMenu;
pub use list::row::PullRequestRow;
pub use list::view::PullRequestList;

pub use detail::{PullRequestDetail, Tab as DetailTab};

use detail::DetailEvent;
pub use warm::{WARM_DELAY, warmed_repository};

use crate::AppState;
use crate::commands::{Availability, Category, Command, CommandRegistry};
use crate::conversation::recent::RecentDetails;
use crate::panes::{self, Pane};
use crate::screens::Opening;
use crate::shell::{Refresh, ScreenStatus};
use crate::{Screen, active_github_repository};

/// The Pull requests row's sidebar count: open pull requests waiting for my review in the
/// active repository.
pub(crate) fn sidebar_badge(cx: &App) -> Option<crate::screens::SidebarBadge> {
    list::badge::count(cx).map(|count| crate::screens::SidebarBadge {
        count,
        alert: false,
    })
}

/// Registers the screen's actions, commands and the sidebar count.
pub(crate) fn init(cx: &mut App) {
    list::badge::init(cx);
    warm::init(cx);
    cx.on_action(|_: &PullRequests, cx| {
        crate::navigate(Screen::PullRequests, cx);
    });
    // A commit of a pull request, asked for outside this screen (a link in an issue's
    // comment): the screen shows, then the pull request, then the commit in its Files tab.
    // Inside the screen the nearer handlers answer (`PullRequestDetail`, the screen's root).
    cx.on_action(|action: &detail::files::OpenPullCommit, cx| {
        let action = action.clone();
        if active_github_repository(cx).is_none() {
            // No Pull requests screen to show it in: GitHub shows the commit.
            crate::github_status::open_web(
                &format!(
                    "https://{}/{}/{}/pull/{}/commits/{}",
                    action.repo.host,
                    action.repo.owner,
                    action.repo.name,
                    action.number,
                    action.oid
                ),
                cx,
            );
            return;
        }
        crate::navigation::in_main_window(cx, move |window, cx| {
            let Some(shell) = AppState::global(cx).shell() else {
                return;
            };
            let screen = shell.update(cx, |shell, cx| {
                shell.navigate(Screen::PullRequests, window, cx);
                (shell.screen() == Screen::PullRequests)
                    .then(|| shell.screen_view(Screen::PullRequests))
                    .flatten()
            });
            if let Some(screen) = screen.and_then(|view| view.downcast::<PullRequestsScreen>().ok())
            {
                screen.update(cx, |screen, cx| screen.open_commit(&action, window, cx));
            }
        });
    });
    let has_github = Availability::When(Rc::new(|_, cx| active_github_repository(cx).is_some()));
    let commands = [
        Command::new(PullRequests, "Show pull requests", Category::PullRequests)
            .synonyms(&["pull request list", "prs", "pulls"])
            .available(has_github),
        Command::new(Open, "Open selected pull request", Category::PullRequests)
            .available(Availability::InFocus),
        Command::new(
            Checkout,
            "Check out selected pull request",
            Category::PullRequests,
        )
        .synonyms(&["checkout pr"])
        .available(Availability::InFocus),
        Command::new(Filter, "Filter pull requests", Category::PullRequests)
            .synonyms(&["search pull requests"])
            .available(Availability::InFocus),
    ];
    for command in commands {
        CommandRegistry::register(command, cx);
    }
}

/// The Pull requests screen.
#[derive(Debug)]
pub struct PullRequestsScreen {
    /// The screen's own focus, drawn with the list and with a pull request: the shell
    /// focuses it when the screen is shown or the keyboard would go dead, and the screen
    /// hands focus on to the page shown (`focus_page`).
    focus_handle: FocusHandle,
    list: Entity<PullRequestList>,
    /// The pull request shown in place of the list, and its events.
    detail: Option<(Entity<PullRequestDetail>, Subscription)>,
    /// Pull requests opened lately, hidden, for an instant reopen.
    recent: RecentDetails<PullRequestDetail>,
    /// Whether the screen is current (the detail shown polls only then).
    shown: bool,
    /// The screen the shown pull request was opened from (the Inbox), which Back returns
    /// to; `None` when it was opened here. Forgotten when another screen is shown.
    origin: Option<Screen>,
    _shell: Option<Subscription>,
}

impl PullRequestsScreen {
    /// Creates the screen for the main window.
    pub fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let list = cx.new(|cx| PullRequestList::new(window, cx));
        panes::register(cx, |screen: &Self, cx| match &screen.detail {
            Some((detail, _)) => detail.read(cx).panes(cx),
            None => vec![Pane::new("Pull requests", screen.list.focus_handle(cx))],
        });
        let shell = AppState::global(cx).shell().map(|shell| {
            cx.observe(&shell, |this, shell, cx| {
                let shown = shell.read(cx).screen() == Screen::PullRequests;
                this.set_shown(shown, cx);
            })
        });
        PullRequestsScreen {
            focus_handle: cx.focus_handle(),
            list,
            detail: None,
            recent: RecentDetails::default(),
            shown: false,
            origin: None,
            _shell: shell,
        }
    }

    /// The screen became current (`true`) or another one did: the pull request shown polls
    /// only while its screen is current.
    fn set_shown(&mut self, shown: bool, cx: &mut Context<'_, Self>) {
        if self.shown == shown {
            return;
        }
        self.shown = shown;
        if !shown {
            self.origin = None;
        }
        if let Some((detail, _)) = &self.detail {
            detail.update(cx, |detail, cx| detail.set_shown(shown, cx));
        }
    }

    /// Shows pull request `number` of `repo` in place of the list and focuses it: the one
    /// kept from an earlier visit when there is one (drawn complete at once), else a new
    /// detail that draws the list's row in its header until the conversation is read. A
    /// kept one the user opens asks GitHub once ([`Opening`]).
    pub(crate) fn open_detail(
        &mut self,
        repo: RemoteRepo,
        number: u64,
        opening: Opening,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if let Some((detail, _)) = &self.detail
            && detail.read(cx).repo() == &repo
            && detail.read(cx).number() == number
        {
            if opening == Opening::ByUser {
                detail.update(cx, PullRequestDetail::open_again);
            }
            detail.focus_handle(cx).focus(window, cx);
            return;
        }
        self.put_detail_aside(cx);
        let detail = if let Some(kept) = self.recent.take(&repo, number) {
            if opening == Opening::ByUser {
                kept.update(cx, PullRequestDetail::open_again);
            }
            kept
        } else {
            let seed = self.list.read(cx).row_of(&repo, number, cx).cloned();
            cx.new(|cx| PullRequestDetail::new(repo, number, seed, window, cx))
        };
        let shown = self.shown;
        detail.update(cx, |detail, cx| detail.set_shown(shown, cx));
        detail.focus_handle(cx).focus(window, cx);
        self.origin = None;
        let events = cx.subscribe_in(&detail, window, |this, _, event, window, cx| match event {
            DetailEvent::Back => this.back(window, cx),
        });
        self.detail = Some((detail, events));
        cx.notify();
    }

    /// Shows the commit `action` names: its pull request in place of the list (or of the one
    /// shown), then the commit's own diff in its Files tab.
    fn open_commit(
        &mut self,
        action: &detail::files::OpenPullCommit,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.open_detail(
            action.repo.clone(),
            action.number,
            Opening::Restored,
            window,
            cx,
        );
        if let Some((detail, _)) = &self.detail {
            let oid = action.oid.clone();
            detail.update(cx, |detail, cx| detail.open_commit(oid, window, cx));
        }
    }

    /// Records that the pull request shown was opened from `origin`, so Back returns there
    /// (ignored when `origin` is this screen).
    pub(crate) fn set_origin(&mut self, origin: Screen) {
        self.origin = (origin != Screen::PullRequests && self.detail.is_some()).then_some(origin);
    }

    /// Back from the pull request (Esc): to the screen it was opened from when there is one
    /// (the Inbox, whose cursor stayed), else to the list. Either way the pull request is
    /// kept aside for an instant reopen.
    fn back(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let origin = self.origin.take();
        self.close_detail(window, cx);
        if let Some(origin) = origin {
            crate::navigate(origin, cx);
        }
    }

    /// Returns to the list, which kept its selection and scroll. The pull request is kept
    /// aside, hidden, for an instant reopen.
    pub(crate) fn close_detail(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.put_detail_aside(cx) {
            self.list.focus_handle(cx).focus(window, cx);
            cx.notify();
        }
    }

    /// Hides the pull request shown and keeps it with the recent ones; `false` if none was
    /// shown.
    fn put_detail_aside(&mut self, cx: &mut Context<'_, Self>) -> bool {
        let Some((detail, _)) = self.detail.take() else {
            return false;
        };
        let (repo, number) = detail.update(cx, |detail, cx| {
            detail.set_shown(false, cx);
            (detail.repo().clone(), detail.number())
        });
        self.recent.keep(repo, number, detail);
        true
    }

    /// How many pull requests are kept for an instant reopen (tests).
    pub fn kept_details(&self) -> usize {
        self.recent.len()
    }

    /// Focuses the page shown: the pull request, else the list.
    fn focus_page(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        match &self.detail {
            Some((detail, _)) => detail.focus_handle(cx).focus(window, cx),
            None => self.list.focus_handle(cx).focus(window, cx),
        }
    }

    /// The pull request shown in place of the list.
    pub fn detail(&self) -> Option<&Entity<PullRequestDetail>> {
        self.detail.as_ref().map(|(detail, _)| detail)
    }

    /// The list of pull requests.
    pub fn list(&self) -> &Entity<PullRequestList> {
        &self.list
    }

    /// What the status bar shows while the screen is current: the list's count and hint, or
    /// the detail's own hints without the list's count.
    pub(crate) fn status(&self, cx: &App) -> ScreenStatus {
        ScreenStatus::new()
            .summary(self.list.read(cx).summary())
            .hint(Checkout, "Check out")
            .page(|screen: &Self, _| {
                screen.detail.as_ref().map(|_| {
                    ScreenStatus::new()
                        .hint(crate::pull_requests::Back, "Back")
                        .hint(crate::pull_requests::Comment, "Comment")
                })
            })
    }
}

impl Focusable for PullRequestsScreen {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for PullRequestsScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        if self.focus_handle.is_focused(window) {
            cx.defer_in(window, Self::focus_page);
        }
        // Drawn means current (the shell's observer tells when another screen is).
        if !self.shown {
            let entity = cx.entity();
            cx.defer(move |cx| entity.update(cx, |screen, cx| screen.set_shown(true, cx)));
        }
        let root = div()
            .id("pull-requests-screen")
            .track_focus(&self.focus_handle)
            // F5 refreshes this screen: the list handles it itself, nearer
            // the focus; a pull request is refreshed here.
            .on_action(cx.listener(|this, _: &Refresh, _, cx| {
                if let Some((detail, _)) = &this.detail {
                    detail.update(cx, PullRequestDetail::refresh);
                }
            }))
            // A commit of another pull request (a review thread's commit link): open that
            // pull request, then the commit in its Files tab. The shown one handles its own.
            .on_action(cx.listener(|this, action: &detail::files::OpenPullCommit, window, cx| {
                this.open_commit(action, window, cx);
            }))
            .size_full();
        match &self.detail {
            Some((detail, _)) => root.child(detail.clone()),
            None => root.child(self.list.clone()),
        }
    }
}
