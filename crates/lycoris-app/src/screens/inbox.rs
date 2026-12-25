//! The Inbox: every signed-in account's GitHub notifications, at the
//! top of the sidebar (Ctrl+6) with the unread count as its badge.
//!
//! - **Filter column** (200 px): the views (Unread, All, Participating, Saved) with counts,
//!   the reason chips (review requested, mentioned, assigned, workflow runs, commented, state
//!   changed) and the repositories, each narrowing the current view. Clicking a chosen chip
//!   again clears it.
//! - **List**: 56 px rows in date or repository sections. An unread row has the accent dot
//!   and a primary title; the second line says where, which number, why and when ("octo/app
//!   #418 review requested 2h"). The leading icon is the subject's state once the batched
//!   GraphQL read has it ([`Inbox::show`] asks for the rows on screen). The listing (filter,
//!   order, sections) is worked out when the inbox, the filter or the grouping changes, not
//!   per frame, and only the rows in view are built (a measured list).
//! - **Keys** (InboxList): ↑/↓ move, Enter opens (`open`), E done, Shift+I mark read, S save,
//!   M unsubscribe, X select, Shift+↑/↓ extend the selection. Actions apply to the selection,
//!   or to the row under the cursor when nothing is selected. Hovering a row (or the cursor
//!   row) shows its buttons.
//! - **Mouse**: one click opens a row, as in the pull request and issue lists (the keys move
//!   without opening); Ctrl+click opens its page on GitHub and stays on the list. A right
//!   click (Shift+F10 and Menu on the cursor row) opens the row's menu: Open, Open on GitHub,
//!   Copy link, then the triage actions the keys run.
//! - **Done** hides threads at once and offers Undo for as long as the toast shows; only then
//!   is GitHub told ([`Inbox::hold_done`]). **Mark all as read** has the same shape
//!   ([`Inbox::hold_all_read`]): GitHub can take neither back. Mark read and unsubscribe are
//!   sent at once, and a refusal rolls the change back and says why in a banner over the list.
//!
//! A segmented control at the top switches to **Pull requests**: the cross-repository pull
//! request dashboard ([`Dashboard`]), built the first time it is shown, paused while the
//! Notifications segment is up, and refreshed when a notification arrives.
//!
//! The inbox model is created at startup (`init`) so the badge and desktop notifications
//! work before the screen is first shown; `reveal` shows one thread (a desktop
//! notification's click).

mod actions;
mod open;
mod rows;
mod states;

use std::collections::HashSet;
use std::rc::Rc;

use chrono::{DateTime, Utc};
use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, ClipboardItem, Context, DismissEvent, Entity,
    FocusHandle, Focusable, InteractiveElement as _, IntoElement, ListAlignment, ListState,
    MouseButton, MouseDownEvent, ParentElement as _, Pixels, Point, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, list,
    prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_state::{
    ACTION_TOAST_DURATION, Inbox, InboxEvent, InboxFilter, InboxThread, InboxView, NewNotice,
    ReasonGroup, RepoKey, ThreadKey,
};
use lycoris_theme::{ActiveTheme as _, Typography, metrics};
use lycoris_ui::github::StateIcon;
use lycoris_ui::{
    Banner, Button, ButtonSize, Counter, EmptyState, Icon, IconButton, IconButtonSize, ListHeader,
    ListRow, Menu, MenuEntry, Placeholder, RowSelection, ScrollbarOverlay, Segmented,
    StyledExt as _, menu_actions, popover_at,
};

pub use actions::{
    Done, ExtendNext, ExtendPrevious, MarkAllRead, MarkRead, Open, OpenOnGitHub, Save, Show,
    ShowAll, ShowNotifications, ShowParticipating, ShowPullRequests, ShowSaved, ShowUnread,
    Subscribe, ToggleSelect, Unsubscribe,
};

use self::rows::{Grouping, Leading, Tint};
use self::states::Body;
use super::Screen;
use crate::accounts::SignIn;
use crate::clock::Age;
use crate::commands::{Availability, Category, Command, CommandRegistry};
use crate::github_status::{self, ProblemAction};
use crate::inline_text::TitleText;
use crate::navigation::in_main_window;
use crate::panes::{self, ContextMenu, Pane};
use crate::pull_requests::Dashboard;
use crate::shell::ScreenStatus;
use crate::{AppState, Refresh};

/// How many rows' subject states one look at the list asks for.
const STATUS_ROWS: usize = 50;

/// List rows drawn beyond the viewport, above and below.
const OVERDRAW_ROWS: f32 = 10.;

/// One row of the notification list.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Entry {
    /// A date or repository section's title.
    Header(SharedString),
    /// The thread at this position of the listing.
    Thread(usize),
}

/// The app's inbox and the thread a desktop notification asked to show.
struct InboxGlobal {
    inbox: Entity<Inbox>,
    reveal: Entity<RevealRequest>,
}

impl gpui::Global for InboxGlobal {}

/// A thread to show once the Inbox screen exists.
#[derive(Default)]
struct RevealRequest(Option<ThreadKey>);

/// Creates the inbox model and registers the actions that work from anywhere.
pub(crate) fn init(cx: &mut App) {
    let state = AppState::global(cx);
    let context = state.github.clone();
    let data = state.workspace.read(cx).services().db.clone();
    let inbox = cx.new(|cx| Inbox::new(context, data, cx));
    let reveal = cx.new(|_| RevealRequest::default());
    cx.set_global(InboxGlobal { inbox, reveal });

    cx.on_action(|_: &Show, cx| {
        crate::navigate(Screen::Inbox, cx);
    });
    cx.on_action(|_: &MarkAllRead, cx| mark_all_read(cx));
    cx.on_action(|_: &ShowUnread, cx| {
        with_screen(cx, |s, w, cx| s.show_view(InboxView::Unread, w, cx));
    });
    cx.on_action(|_: &ShowAll, cx| with_screen(cx, |s, w, cx| s.show_view(InboxView::All, w, cx)));
    cx.on_action(|_: &ShowParticipating, cx| {
        with_screen(cx, |s, w, cx| s.show_view(InboxView::Participating, w, cx));
    });
    cx.on_action(|_: &ShowSaved, cx| {
        with_screen(cx, |s, w, cx| s.show_view(InboxView::Saved, w, cx));
    });
    cx.on_action(|_: &ShowNotifications, cx| {
        with_screen(cx, |s, w, cx| s.set_segment(Segment::Notifications, w, cx));
    });
    cx.on_action(|_: &ShowPullRequests, cx| {
        with_screen(cx, |s, w, cx| s.set_segment(Segment::PullRequests, w, cx));
    });
    let has_unread = Availability::When(Rc::new(|_, cx| unread_count(cx) > 0));
    for command in [
        Command::new(Show, "Show inbox", Category::Inbox).synonyms(&[
            "notifications",
            "inbox",
            "pull request dashboard",
        ]),
        Command::new(
            MarkAllRead,
            "Mark all notifications as read",
            Category::Inbox,
        )
        .synonyms(&["clear notifications", "read all"])
        .available(has_unread),
        Command::new(Open, "Open notification", Category::Inbox).available(Availability::InFocus),
        Command::new(Done, "Mark notification as done", Category::Inbox)
            .synonyms(&["archive notification", "dismiss"])
            .available(Availability::InFocus),
        Command::new(MarkRead, "Mark notification as read", Category::Inbox)
            .available(Availability::InFocus),
        Command::new(Save, "Save notification for later", Category::Inbox)
            .synonyms(&["bookmark", "keep"])
            .available(Availability::InFocus),
        Command::new(Unsubscribe, "Unsubscribe from thread", Category::Inbox)
            .synonyms(&["mute", "ignore"])
            .available(Availability::InFocus),
        Command::new(Subscribe, "Subscribe to thread", Category::Inbox)
            .synonyms(&["watch", "unmute"])
            .available(Availability::InFocus),
        Command::new(OpenOnGitHub, "Open notification on GitHub", Category::Inbox)
            .synonyms(&["browser", "web"])
            .available(Availability::InFocus),
        Command::new(ShowUnread, "Show unread notifications", Category::Inbox),
        Command::new(ShowAll, "Show all notifications", Category::Inbox),
        Command::new(
            ShowParticipating,
            "Show participating notifications",
            Category::Inbox,
        ),
        Command::new(ShowSaved, "Show saved notifications", Category::Inbox)
            .synonyms(&["saved for later", "bookmarks"]),
        Command::new(ShowNotifications, "Show notifications", Category::Inbox),
        Command::new(
            ShowPullRequests,
            "Show pull request dashboard",
            Category::Inbox,
        )
        .synonyms(&["review requests", "my pull requests", "pr inbox"]),
    ] {
        CommandRegistry::register(command, cx);
    }
}

/// Shows the Inbox and runs `f` on it once the current update ends.
fn with_screen(
    cx: &mut App,
    f: impl FnOnce(&mut InboxScreen, &mut Window, &mut Context<'_, InboxScreen>) + 'static,
) {
    in_main_window(cx, move |window, cx| {
        let Some(shell) = AppState::global(cx).shell() else {
            return;
        };
        let screen = shell.update(cx, |shell, cx| {
            shell.navigate(Screen::Inbox, window, cx);
            (shell.screen() == Screen::Inbox)
                .then(|| shell.screen_view(Screen::Inbox))
                .flatten()
        });
        if let Some(screen) = screen.and_then(|view| view.downcast::<InboxScreen>().ok()) {
            screen.update(cx, |screen, cx| f(screen, window, cx));
        }
    });
}

/// Draws every notification read and posts "Marked 12 as read" with Undo; GitHub hears of it
/// when the toast's time is up, as with Done, because it cannot mark a thread unread again.
fn mark_all_read(cx: &mut App) {
    let Some(inbox) = model(cx) else {
        return;
    };
    let Some(hold) = inbox.update(cx, |inbox, cx| {
        inbox.hold_all_read(ACTION_TOAST_DURATION, cx)
    }) else {
        return;
    };
    crate::undo::post_with_undo(
        NewNotice::success(format!("Marked {} as read", hold.marked)),
        move |_, cx| inbox.update(cx, |inbox, cx| inbox.release_all_read(hold, cx)),
        cx,
    );
}

/// The app's inbox model; `None` only before `init`.
pub fn model(cx: &App) -> Option<Entity<Inbox>> {
    cx.try_global::<InboxGlobal>()
        .map(|global| global.inbox.clone())
}

/// Unread threads across accounts: the sidebar badge.
pub(crate) fn unread_count(cx: &App) -> usize {
    model(cx).map_or(0, |inbox| inbox.read(cx).unread_count())
}

/// Shows the Inbox with `key`'s thread under the cursor.
pub(crate) fn reveal(key: ThreadKey, cx: &mut App) {
    if let Some(global) = cx.try_global::<InboxGlobal>() {
        let request = global.reveal.clone();
        request.update(cx, |request, cx| {
            request.0 = Some(key);
            cx.notify();
        });
    }
    crate::navigate(Screen::Inbox, cx);
}

/// The status bar while the Inbox is current.
pub(crate) fn status() -> ScreenStatus {
    ScreenStatus::new().hint(Done, "Done").hint(Open, "Open")
}

/// The time rows are dated against: the app clock, pinned for golden renders.
fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(crate::clock::now(), 0).unwrap_or_else(Utc::now)
}

/// The Inbox's two segments.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Segment {
    /// The notification threads.
    #[default]
    Notifications,
    /// The cross-repository pull request dashboard.
    PullRequests,
}

/// One row of the filter column: a view, a reason chip or a repository.
#[derive(Clone, Debug, PartialEq, Eq)]
enum FilterRow {
    View(InboxView),
    Reason(ReasonGroup),
    Repository(RepoKey),
}

/// The Inbox screen's view.
pub struct InboxScreen {
    /// The screen's own handle: focusing it focuses the current segment.
    root_focus: FocusHandle,
    /// The notification list (or the state shown in its place).
    focus_handle: FocusHandle,
    segment: Segment,
    dashboard: Option<Entity<Dashboard>>,
    inbox: Option<Entity<Inbox>>,
    filter: InboxFilter,
    grouping: Grouping,
    /// The filter column's focus: ↑/↓ move its cursor, Enter applies the row.
    filters_focus: FocusHandle,
    /// The filter row under the column's keyboard cursor, by index in `filter_rows`.
    filter_cursor: usize,
    /// The row the keys act on.
    cursor: Option<ThreadKey>,
    /// Where the cursor row was in the list when last seen: when that thread leaves the
    /// listing (marked read in the Unread view, done), the cursor takes the row now there.
    cursor_row: usize,
    /// Rows picked with X or Shift+↑/↓; actions apply to these when there are any.
    selected: HashSet<ThreadKey>,
    /// The listed threads, as indices into the inbox's threads in the order shown, and how
    /// many threads the inbox had when they were worked out.
    listing: (Vec<usize>, usize),
    /// The list's rows: section titles and threads.
    entries: Vec<Entry>,
    list: ListState,
    /// The last refused write's message, shown over the list until dismissed.
    write_error: Option<SharedString>,
    /// The open row menu and where it opened (window coordinates).
    row_menu: Option<(Point<Pixels>, Entity<Menu>)>,
    _subscriptions: Vec<Subscription>,
}

impl std::fmt::Debug for InboxScreen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InboxScreen")
            .field("filter", &self.filter)
            .field("cursor", &self.cursor)
            .field("selected", &self.selected.len())
            .finish_non_exhaustive()
    }
}

impl InboxScreen {
    /// The screen over the app's inbox, on the Unread view.
    pub fn new(window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let inbox = model(cx);
        let root_focus = cx.focus_handle();
        let mut subscriptions = vec![cx.on_focus(&root_focus, window, |this, window, cx| {
            this.focus_segment(window, cx);
        })];
        if let Some(inbox) = &inbox {
            subscriptions.push(cx.subscribe(inbox, |this, _, event, cx| match event {
                InboxEvent::Changed => this.listing_changed(cx),
                InboxEvent::WriteFailed(error) => {
                    this.write_error = Some(error.to_string().into());
                    cx.notify();
                }
                // The dashboard's searches run again when a notification arrives.
                InboxEvent::Arrived(_) => {
                    if let Some(dashboard) = &this.dashboard {
                        dashboard.update(cx, Dashboard::refresh);
                    }
                }
            }));
        }
        // The dashboard shows itself when drawn; leaving the Inbox stops its searches.
        if let Some(shell) = AppState::global(cx).shell() {
            subscriptions.push(cx.observe(&shell, |this, shell, cx| {
                if shell.read(cx).screen() != Screen::Inbox
                    && let Some(dashboard) = &this.dashboard
                {
                    dashboard.update(cx, |dashboard, cx| dashboard.set_shown(false, cx));
                }
            }));
        }
        let reveal = cx
            .try_global::<InboxGlobal>()
            .map(|global| global.reveal.clone());
        if let Some(reveal) = &reveal {
            subscriptions.push(cx.observe(reveal, |this, reveal, cx| {
                this.take_reveal(&reveal, cx);
            }));
        }
        // A new density, font or size changes every row's height: measure them all again.
        crate::settings::on_row_metrics_change(cx, |screen: &mut Self, cx| {
            crate::settings::forget_row_heights(&screen.list);
            cx.notify();
        });
        let mut screen = Self {
            root_focus,
            focus_handle: cx.focus_handle(),
            segment: Segment::default(),
            dashboard: None,
            inbox,
            filter: InboxFilter::default(),
            grouping: Grouping::default(),
            filters_focus: cx.focus_handle(),
            filter_cursor: 0,
            cursor: None,
            cursor_row: 0,
            selected: HashSet::new(),
            listing: (Vec::new(), 0),
            entries: Vec::new(),
            list: ListState::new(0, ListAlignment::Top, metrics::ROW_HEIGHT * OVERDRAW_ROWS),
            write_error: None,
            row_menu: None,
            _subscriptions: subscriptions,
        };
        if let Some(reveal) = reveal {
            screen.take_reveal(&reveal, cx);
        }
        screen.listing_changed(cx);
        panes::register(cx, |screen: &Self, cx| screen.panes(cx));
        screen
    }

    /// The segment showing.
    pub fn segment(&self) -> Segment {
        self.segment
    }

    /// The Pull requests segment's dashboard, built the first time that segment is shown.
    pub fn dashboard(&self) -> Option<&Entity<Dashboard>> {
        self.dashboard.as_ref()
    }

    /// Shows `segment`, building the dashboard the first time, and focuses it.
    pub fn set_segment(
        &mut self,
        segment: Segment,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if segment == Segment::PullRequests && self.dashboard.is_none() {
            self.dashboard = Some(cx.new(|cx| Dashboard::new(window, cx)));
        }
        self.segment = segment;
        if let Some(dashboard) = &self.dashboard {
            dashboard.update(cx, |dashboard, cx| {
                dashboard.set_shown(segment == Segment::PullRequests, cx);
            });
        }
        self.focus_segment(window, cx);
        cx.notify();
    }

    fn focus_segment(&self, window: &mut Window, cx: &mut Context<'_, Self>) {
        match (&self.dashboard, self.segment) {
            (Some(dashboard), Segment::PullRequests) => {
                dashboard.read(cx).focus_handle(cx).focus(window, cx);
            }
            _ => self.focus_handle.focus(window, cx),
        }
    }

    /// The filter in effect.
    pub fn filter(&self) -> &InboxFilter {
        &self.filter
    }

    /// The open row menu (right click, Shift+F10), if any.
    pub fn row_menu(&self) -> Option<&Entity<Menu>> {
        self.row_menu.as_ref().map(|(_, menu)| menu)
    }

    /// The thread under the cursor.
    pub fn cursor(&self) -> Option<&ThreadKey> {
        self.cursor.as_ref()
    }

    /// The selected threads, in list order.
    pub fn selected(&self, cx: &App) -> Vec<ThreadKey> {
        self.shown_keys(cx)
            .into_iter()
            .filter(|key| self.selected.contains(key))
            .collect()
    }

    /// The threads the list shows, in order.
    pub fn shown_keys(&self, cx: &App) -> Vec<ThreadKey> {
        self.shown(cx).iter().map(|thread| thread.key()).collect()
    }

    /// Shows `view`, keeping the reason and repository narrowing.
    pub fn set_view(&mut self, view: InboxView, cx: &mut Context<'_, Self>) {
        self.filter.view = view;
        self.filter_changed(cx);
    }

    /// The filter changed: the cursor stays on its thread if the new listing has it, else
    /// starts at the top.
    fn filter_changed(&mut self, cx: &mut Context<'_, Self>) {
        self.cursor_row = 0;
        self.listing_changed(cx);
    }

    /// Shows `view` in the Notifications segment and focuses the list (Alt+1…4).
    fn show_view(&mut self, view: InboxView, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.segment != Segment::Notifications {
            self.set_segment(Segment::Notifications, window, cx);
        }
        self.set_view(view, cx);
    }

    /// The panes for F6: the filter column and the list, or the dashboard's.
    fn panes(&self, cx: &App) -> Vec<Pane> {
        match (&self.dashboard, self.segment) {
            (Some(dashboard), Segment::PullRequests) => dashboard.read(cx).panes(),
            _ => vec![
                Pane::new("Filters", self.filters_focus.clone()),
                Pane::new("Notifications", self.focus_handle.clone()),
            ],
        }
    }

    /// The filter column's rows with their counts, top to bottom: every view, the reasons
    /// with threads in the view (or chosen), then the repositories with threads.
    fn filter_rows(&self, cx: &App) -> Vec<(FilterRow, usize)> {
        let threads = self
            .inbox
            .as_ref()
            .map_or(&[][..], |inbox| inbox.read(cx).threads());
        let counts = rows::counts(threads, &self.filter);
        let views = InboxView::ALL
            .into_iter()
            .zip(counts.views.iter().copied())
            .map(|(view, count)| (FilterRow::View(view), count));
        let reasons = ReasonGroup::ALL
            .into_iter()
            .zip(counts.reasons.iter().copied())
            .filter(|(group, count)| *count > 0 || self.filter.reason == Some(*group))
            .map(|(group, count)| (FilterRow::Reason(group), count));
        let repositories = counts
            .repositories
            .into_iter()
            .map(|(repository, count)| (FilterRow::Repository(repository), count));
        views.chain(reasons).chain(repositories).collect()
    }

    /// Applies a filter row as a click on it would.
    fn apply_filter(&mut self, row: FilterRow, cx: &mut Context<'_, Self>) {
        match row {
            FilterRow::View(view) => self.set_view(view, cx),
            FilterRow::Reason(group) => self.set_reason(group, cx),
            FilterRow::Repository(repository) => self.set_repository(repository, cx),
        }
    }

    /// Moves the filter column's cursor to `index`, kept in range.
    fn move_filter_cursor(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        let last = self.filter_rows(cx).len().saturating_sub(1);
        self.filter_cursor = index.min(last);
        cx.notify();
    }

    /// The threads the list shows, in order, from the listing worked out at the last change
    /// (worked out again if the inbox changed without saying so).
    fn shown<'a>(&self, cx: &'a App) -> Vec<&'a InboxThread> {
        let Some(inbox) = &self.inbox else {
            return Vec::new();
        };
        let threads = inbox.read(cx).threads();
        let (listing, count) = &self.listing;
        if *count != threads.len() {
            return self.listed(threads);
        }
        listing
            .iter()
            .filter_map(|&index| threads.get(index))
            .collect()
    }

    /// Works out the listing and the list's rows again (the inbox, the filter or the
    /// grouping changed). Rows before the first difference keep their measured heights.
    fn rebuild_listing(&mut self, cx: &App) {
        let Some(inbox) = &self.inbox else {
            return;
        };
        let threads = inbox.read(cx).threads();
        let listing = self.listed_indices(threads);
        let shown: Vec<&InboxThread> = listing
            .iter()
            .filter_map(|&index| threads.get(index))
            .collect();
        let mut entries = Vec::with_capacity(shown.len() + 8);
        for section in rows::sections(&shown, self.grouping, now()) {
            entries.push(Entry::Header(section.title.into()));
            entries.extend(section.rows.into_iter().map(Entry::Thread));
        }
        let common = self
            .entries
            .iter()
            .zip(&entries)
            .take_while(|(old, new)| old == new)
            .count();
        self.list
            .splice(common..self.entries.len(), entries.len() - common);
        self.entries = entries;
        self.listing = (listing, threads.len());
    }

    /// The threads of `threads` the filter lets through, in the order shown.
    fn listed<'a>(&self, threads: &'a [InboxThread]) -> Vec<&'a InboxThread> {
        self.listed_indices(threads)
            .into_iter()
            .filter_map(|index| threads.get(index))
            .collect()
    }

    /// The indices into `threads` of the threads the filter lets through, in the order shown.
    fn listed_indices(&self, threads: &[InboxThread]) -> Vec<usize> {
        let mut listed: Vec<usize> = threads
            .iter()
            .enumerate()
            .filter(|(_, thread)| self.filter.matches(thread))
            .map(|(index, _)| index)
            .collect();
        if self.grouping == Grouping::Repository {
            // Sections in order of their newest thread; the sort is stable, so threads stay
            // newest first inside each.
            let refs: Vec<&InboxThread> = listed
                .iter()
                .filter_map(|&index| threads.get(index))
                .collect();
            let order: Vec<String> = rows::sections(&refs, self.grouping, now())
                .into_iter()
                .map(|section| section.title)
                .collect();
            listed.sort_by_key(|&index| {
                threads.get(index).and_then(|thread| {
                    let title = thread.thread.repository.to_string();
                    order.iter().position(|candidate| *candidate == title)
                })
            });
        }
        listed
    }

    /// Keeps the cursor and selection on listed rows and asks for the states of the rows
    /// on screen.
    fn listing_changed(&mut self, cx: &mut Context<'_, Self>) {
        self.rebuild_listing(cx);
        let keys = self.shown_keys(cx);
        self.selected.retain(|key| keys.contains(key));
        if let Some(index) = self.cursor_index(&keys) {
            self.cursor_row = index;
        } else {
            // An open row menu was opened on that thread, and its entries run on the cursor
            // row: it closes with its thread, or "Done" would land on the row that moves up.
            self.row_menu = None;
            // The cursor's thread left the listing: the row that took its place, or the last.
            // A new listing (another filter, or nothing under the cursor) starts at the top.
            let index = if self.cursor.is_some() {
                self.cursor_row.min(keys.len().saturating_sub(1))
            } else {
                0
            };
            self.cursor = keys.get(index).cloned();
            self.cursor_row = index;
        }
        if let Some(inbox) = self.inbox.clone() {
            let visible: Vec<ThreadKey> = keys.into_iter().take(STATUS_ROWS).collect();
            inbox.update(cx, |inbox, cx| inbox.show(&visible, cx));
        }
        cx.notify();
    }

    fn take_reveal(&mut self, reveal: &Entity<RevealRequest>, cx: &mut Context<'_, Self>) {
        let Some(key) = reveal.update(cx, |request, _| request.0.take()) else {
            return;
        };
        let listed = self
            .inbox
            .as_ref()
            .and_then(|inbox| inbox.read(cx).thread(&key).cloned());
        if let Some(thread) = listed
            && !self.filter.matches(&thread)
        {
            self.filter = InboxFilter {
                view: InboxView::All,
                ..InboxFilter::default()
            };
        }
        self.selected.clear();
        self.cursor = Some(key);
        if self.segment == Segment::PullRequests {
            self.segment = Segment::Notifications;
            if let Some(dashboard) = &self.dashboard {
                dashboard.update(cx, |dashboard, cx| dashboard.set_shown(false, cx));
            }
        }
        self.listing_changed(cx);
        self.scroll_to_cursor(cx);
    }

    /// The threads an action applies to: the selection, else the cursor row.
    fn targets(&self, cx: &App) -> Vec<ThreadKey> {
        let selected = self.selected(cx);
        if selected.is_empty() {
            self.cursor.iter().cloned().collect()
        } else {
            selected
        }
    }

    fn cursor_index(&self, keys: &[ThreadKey]) -> Option<usize> {
        let cursor = self.cursor.as_ref()?;
        keys.iter().position(|key| key == cursor)
    }

    fn move_cursor(
        &mut self,
        to: impl FnOnce(Option<usize>, usize) -> usize,
        extend: bool,
        cx: &mut Context<'_, Self>,
    ) {
        let keys = self.shown_keys(cx);
        if keys.is_empty() {
            return;
        }
        let from = self.cursor_index(&keys);
        let index = to(from, keys.len()).min(keys.len() - 1);
        let Some(target) = keys.get(index).cloned() else {
            return;
        };
        if extend {
            if let Some(from) = from.and_then(|from| keys.get(from)) {
                self.selected.insert(from.clone());
            }
            self.selected.insert(target.clone());
        }
        self.cursor = Some(target);
        self.cursor_row = index;
        self.scroll_to_cursor(cx);
        cx.notify();
    }

    /// Scrolls the cursor row into view.
    fn scroll_to_cursor(&self, cx: &App) {
        let Some(position) = self.cursor_index(&self.shown_keys(cx)) else {
            return;
        };
        if let Some(entry) = self
            .entries
            .iter()
            .position(|entry| *entry == Entry::Thread(position))
        {
            self.list.scroll_to_reveal_item(entry);
        }
    }

    fn toggle_select(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(cursor) = self.cursor.clone()
            && !self.selected.remove(&cursor)
        {
            self.selected.insert(cursor);
        }
        cx.notify();
    }

    fn open(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let (Some(inbox), Some(cursor)) = (self.inbox.clone(), self.cursor.clone()) else {
            return;
        };
        let Some(thread) = inbox.read(cx).thread(&cursor).cloned() else {
            return;
        };
        if thread.thread.unread {
            inbox.update(cx, |inbox, cx| inbox.mark_read(&[cursor], cx));
        }
        if let Some(plan) = open::plan(&thread) {
            open::open(plan, window, cx);
        }
    }

    fn open_on_github(&mut self, cx: &mut Context<'_, Self>) {
        let url = self.cursor.as_ref().and_then(|cursor| {
            let inbox = self.inbox.as_ref()?.read(cx);
            open::web_url(inbox.thread(cursor)?)
        });
        if let Some(url) = url {
            github_status::open_web(&url, cx);
        }
    }

    /// The menu of `key`'s thread, opened at `at`. The cursor moves to the thread first, and
    /// a selection it is not part of is dropped, so each entry is the action its key runs.
    fn open_row_menu(
        &mut self,
        key: ThreadKey,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let thread = self
            .inbox
            .as_ref()
            .and_then(|inbox| inbox.read(cx).thread(&key).cloned());
        let Some(thread) = thread else {
            return;
        };
        if !self.selected.contains(&key) {
            self.selected.clear();
        }
        // Where the cursor now is, so that it takes the row that moves up there if this
        // thread leaves the listing (`listing_changed`).
        if let Some(index) = self.shown_keys(cx).iter().position(|shown| *shown == key) {
            self.cursor_row = index;
        }
        self.cursor = Some(key);
        let shortcut = |action: &dyn gpui::Action| {
            crate::diff_pane::shortcut_text(action, &self.focus_handle, window, cx)
        };
        let entry = |label: &'static str, action: fn() -> Box<dyn gpui::Action>| {
            let entry = MenuEntry::new(label, move |window: &mut Window, cx: &mut App| {
                window.dispatch_action(action(), cx);
            });
            match shortcut(action().as_ref()) {
                Some(key) => entry.shortcut(key),
                None => entry,
            }
        };
        let open = entry("Open", || Box::new(Open));
        let on_github = entry("Open on GitHub", || Box::new(OpenOnGitHub));
        let read = entry("Mark as read", || Box::new(MarkRead)).disabled(!thread.thread.unread);
        let save = if thread.saved_at.is_some() {
            entry("Remove from saved", || Box::new(Save))
        } else {
            entry("Save for later", || Box::new(Save))
        };
        let done = entry("Done", || Box::new(Done));
        let unsubscribe = entry("Unsubscribe", || Box::new(Unsubscribe));
        let url = open::web_url(&thread);
        let menu = Menu::build(window, cx, move |menu| {
            let menu = menu.entry(open);
            // A thread whose host cannot be named has no page to open or copy.
            let menu = match url {
                Some(url) => menu.entry(on_github).entry(MenuEntry::new(
                    "Copy link",
                    move |_, cx: &mut App| {
                        cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
                    },
                )),
                None => menu,
            };
            menu.separator()
                .entry(read)
                .entry(save)
                .entry(done)
                .entry(unsubscribe)
        });
        cx.subscribe(&menu, |this, _, _: &DismissEvent, cx| {
            this.row_menu = None;
            cx.notify();
        })
        .detach();
        self.row_menu = Some((at, menu));
        cx.notify();
    }

    /// Shift+F10 or Menu: the cursor row's menu, below the row.
    fn open_row_menu_from_keyboard(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(key) = self.cursor.clone() else {
            return;
        };
        let Some(position) = self.cursor_index(&self.shown_keys(cx)) else {
            return;
        };
        let bounds = self
            .entries
            .iter()
            .position(|entry| *entry == Entry::Thread(position))
            .and_then(|entry| self.list.bounds_for_item(entry));
        if let Some(bounds) = bounds {
            let at = gpui::point(
                bounds.left() + metrics::KEYBOARD_MENU_INSET,
                bounds.bottom(),
            );
            self.open_row_menu(key, at, window, cx);
        }
    }

    fn mark_read(&mut self, cx: &mut Context<'_, Self>) {
        let keys = self.targets(cx);
        if let Some(inbox) = &self.inbox {
            inbox.update(cx, |inbox, cx| inbox.mark_read(&keys, cx));
        }
    }

    /// Hides the targets and posts "Marked as done" with Undo; GitHub hears of it when the
    /// toast's time is up.
    fn done(&mut self, cx: &mut Context<'_, Self>) {
        let keys = self.targets(cx);
        let Some(inbox) = self.inbox.clone() else {
            return;
        };
        if keys.is_empty() {
            return;
        }
        // The cursor moves on to the next row that stays.
        let shown = self.shown_keys(cx);
        let next = self.cursor_index(&shown).and_then(|from| {
            let (before, after) = shown.split_at_checked(from)?;
            after
                .iter()
                .chain(before.iter().rev())
                .find(|key| !keys.contains(key))
                .cloned()
        });
        self.cursor = next;
        self.selected.clear();
        inbox.update(cx, |inbox, cx| {
            inbox.hold_done(&keys, ACTION_TOAST_DURATION, cx);
        });
        let title = match keys.len() {
            1 => "Marked as done".to_owned(),
            count => format!("Marked {count} as done"),
        };
        crate::undo::post_with_undo(
            NewNotice::success(title),
            move |_, cx| inbox.update(cx, |inbox, cx| inbox.release_done(&keys, cx)),
            cx,
        );
    }

    /// Saves the targets, or unsaves them when every one is saved already.
    fn save(&mut self, cx: &mut Context<'_, Self>) {
        let keys = self.targets(cx);
        let Some(inbox) = self.inbox.clone() else {
            return;
        };
        let all_saved = keys.iter().all(|key| {
            inbox
                .read(cx)
                .thread(key)
                .is_some_and(|thread| thread.saved_at.is_some())
        });
        inbox.update(cx, |inbox, cx| inbox.set_saved(&keys, !all_saved, cx));
    }

    fn set_subscribed(&mut self, subscribed: bool, cx: &mut Context<'_, Self>) {
        let keys = self.targets(cx);
        if let Some(inbox) = &self.inbox {
            inbox.update(cx, |inbox, cx| inbox.set_subscribed(&keys, subscribed, cx));
        }
    }

    fn set_reason(&mut self, reason: ReasonGroup, cx: &mut Context<'_, Self>) {
        self.filter.reason = (self.filter.reason != Some(reason)).then_some(reason);
        self.filter_changed(cx);
    }

    fn set_repository(&mut self, repository: RepoKey, cx: &mut Context<'_, Self>) {
        self.filter.repository =
            (self.filter.repository.as_ref() != Some(&repository)).then_some(repository);
        self.filter_changed(cx);
    }

    fn clear_filters(&mut self, cx: &mut Context<'_, Self>) {
        self.filter.reason = None;
        self.filter.repository = None;
        self.filter_changed(cx);
    }

    fn render_header(&self, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let unread = self
            .inbox
            .as_ref()
            .map_or(0, |inbox| inbox.read(cx).unread_count());
        let screen = cx.weak_entity();
        let segments = cx.weak_entity();
        let notifications = self.segment == Segment::Notifications;
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap_3()
            .h(cx.theme().panel_header_height())
            .px(cx.theme().row_text_inset())
            .border_b(metrics::HAIRLINE)
            .border_color(colors.border_subtle)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .type_style(typography.md_medium())
                    .text_color(colors.text_primary)
                    // The unread count belongs to the title, never to a segment it could be
                    // read as counting.
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .mr_2()
                            .child("Inbox")
                            .child(Counter::new(unread)),
                    )
                    .child(
                        Segmented::new("inbox-segment")
                            .segment("Notifications")
                            .segment("Pull requests")
                            .selected(usize::from(!notifications))
                            .on_select(move |index, window, cx| {
                                let segment = if index == 1 {
                                    Segment::PullRequests
                                } else {
                                    Segment::Notifications
                                };
                                segments
                                    .update(cx, |this, cx| this.set_segment(segment, window, cx))
                                    .ok();
                            }),
                    ),
            )
            .when(notifications, |header| {
                header.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .type_style(typography.sm())
                                .text_color(colors.text_secondary)
                                .child("Group by"),
                        )
                        .child(
                            Segmented::new("inbox-grouping")
                                .segment("Date")
                                .segment("Repository")
                                .selected(usize::from(self.grouping == Grouping::Repository))
                                .on_select(move |index, _, cx| {
                                    let grouping = if index == 1 {
                                        Grouping::Repository
                                    } else {
                                        Grouping::Date
                                    };
                                    screen
                                        .update(cx, |this, cx| {
                                            this.grouping = grouping;
                                            this.listing_changed(cx);
                                        })
                                        .ok();
                                }),
                        )
                        .child(
                            Button::new("inbox-mark-all-read", "Mark all as read")
                                .ghost()
                                .size(ButtonSize::Sm)
                                .disabled(unread == 0)
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(MarkAllRead), cx);
                                }),
                        ),
                )
            })
    }

    fn render_filters(&self, window: &Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let colors = cx.theme().colors;
        let focused = self.filters_focus.is_focused(window);
        let ring = panes::ring(&self.filters_focus, window, cx);
        let rows = self.filter_rows(cx);
        let cursor = self.filter_cursor.min(rows.len().saturating_sub(1));
        let mut column: Vec<AnyElement> = Vec::new();
        let mut repository_index = 0;
        let mut reasons_header = false;
        for (index, (row, count)) in rows.into_iter().enumerate() {
            let (id, icon, label, chosen) = match &row {
                FilterRow::View(view) => {
                    let (label, icon) = rows::view_label(*view);
                    let id = format!("inbox-view-{}", label.to_lowercase());
                    (id, icon, label.to_owned(), self.filter.view == *view)
                }
                FilterRow::Reason(group) => {
                    let label = rows::reason_label(*group);
                    let id = format!("inbox-reason-{}", label.to_lowercase().replace(' ', "-"));
                    let chosen = self.filter.reason == Some(*group);
                    (id, rows::reason_icon(*group), label.to_owned(), chosen)
                }
                FilterRow::Repository(repository) => {
                    let id = format!("inbox-repo-{repository_index}");
                    repository_index += 1;
                    let chosen = self.filter.repository.as_ref() == Some(repository);
                    (id, IconName::Folder, repository.repo.to_string(), chosen)
                }
            };
            // "Reasons" follows the views; "Repositories" comes before the first repository.
            // With no reasons (an empty inbox) there is no heading over nothing.
            if !matches!(row, FilterRow::View(_)) && !reasons_header {
                column.push(
                    div()
                        .debug_selector(|| "inbox-reasons-header".into())
                        .child(ListHeader::new("Reasons"))
                        .into_any_element(),
                );
                reasons_header = true;
            }
            if matches!(row, FilterRow::Repository(_)) && repository_index == 1 {
                column.push(ListHeader::new("Repositories").into_any_element());
            }
            let selection = if focused && index == cursor {
                RowSelection::Focused
            } else if chosen {
                RowSelection::Unfocused
            } else {
                RowSelection::None
            };
            column.push(Self::filter_row(
                id,
                icon,
                label,
                count,
                selection,
                // A click narrows the list and leaves the keyboard on it, as before.
                cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.filter_cursor = index;
                    this.apply_filter(row.clone(), cx);
                    this.focus_handle.focus(window, cx);
                }),
            ));
        }
        div()
            .id("inbox-filters")
            .key_context("InboxFilters Menu")
            .track_focus(&self.filters_focus)
            .on_action(cx.listener(|this, _: &menu_actions::SelectNext, _, cx| {
                this.move_filter_cursor(this.filter_cursor + 1, cx);
            }))
            .on_action(
                cx.listener(|this, _: &menu_actions::SelectPrevious, _, cx| {
                    this.move_filter_cursor(this.filter_cursor.saturating_sub(1), cx);
                }),
            )
            .on_action(cx.listener(|this, _: &menu_actions::SelectFirst, _, cx| {
                this.move_filter_cursor(0, cx);
            }))
            .on_action(cx.listener(|this, _: &menu_actions::SelectLast, _, cx| {
                this.move_filter_cursor(usize::MAX, cx);
            }))
            .on_action(cx.listener(|this, _: &menu_actions::Confirm, _, cx| {
                let rows = this.filter_rows(cx);
                if let Some((row, _)) = rows.into_iter().nth(this.filter_cursor) {
                    this.apply_filter(row, cx);
                }
            }))
            .relative()
            .flex()
            .flex_col()
            .flex_none()
            .w(metrics::INBOX_FILTERS_WIDTH)
            .h_full()
            .p_2()
            .overflow_y_scroll()
            .border_r(metrics::HAIRLINE)
            .border_color(colors.border_subtle)
            .children(column)
            .children(ring)
    }

    fn filter_row(
        id: String,
        icon: IconName,
        label: String,
        count: usize,
        selection: RowSelection,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        let selector = id.clone();
        div()
            .debug_selector(move || selector)
            .child(
                ListRow::new(SharedString::from(id))
                    .icon(icon)
                    .label(label)
                    .trailing(Counter::new(count))
                    .selection(selection)
                    .on_click(on_click),
            )
            .into_any_element()
    }

    fn render_row(
        &self,
        thread: &InboxThread,
        position: usize,
        focused: bool,
        now: DateTime<Utc>,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let key = thread.key();
        let at_cursor = self.cursor.as_ref() == Some(&key);
        let picked = self.selected.contains(&key);
        let fill = match (at_cursor || picked, focused) {
            (false, _) => None,
            (true, true) => Some(colors.accent_subtle),
            (true, false) => Some(colors.sel_panel),
        };
        let meta_color = if fill.is_some() {
            colors.text_secondary
        } else {
            colors.meta_text_on(&[colors.bg_panel, colors.hover_panel])
        };
        let unread = thread.thread.unread;
        let leading = match rows::leading(thread) {
            Leading::State(state) => StateIcon::new(state).into_any_element(),
            Leading::Icon(icon, tint) => Icon::new(icon)
                .size(metrics::ICON_MD)
                .color(match tint {
                    Tint::Neutral => colors.icon_default,
                    Tint::Success => colors.success,
                    Tint::Danger => colors.danger,
                })
                .into_any_element(),
        };
        let age = Age::short("inbox-updated", thread.thread.updated_at.timestamp())
            .seen_at(now.timestamp());
        let mut meta: Vec<AnyElement> = vec![
            div()
                .flex_shrink(1.)
                .min_w_0()
                .truncate()
                .child(thread.thread.repository.name.clone())
                .into_any_element(),
        ];
        if let Some(number) = rows::number(thread) {
            meta.push(div().flex_none().child(number).into_any_element());
        }
        meta.push(
            div()
                .flex_none()
                .child(rows::reason_words(&thread.thread.reason).into_owned())
                .into_any_element(),
        );
        meta.push(div().flex_none().child(age).into_any_element());
        if thread.saved_at.is_some() {
            meta.push(
                Icon::new(IconName::Bookmark)
                    .size(metrics::ICON_XS)
                    .color(meta_color)
                    .into_any_element(),
            );
        }
        let group: SharedString = format!("inbox-row-{position}").into();
        let row_key = key.clone();
        let menu_key = key.clone();
        div()
            .id(("inbox-row", position))
            .debug_selector(move || format!("inbox-row-{position}"))
            .group(group.clone())
            .flex()
            .items_center()
            .gap_2()
            .flex_none()
            .h(cx.theme().two_line_row_height())
            .px(cx.theme().row_padding())
            .rounded(metrics::RADIUS_MD)
            .when_some(fill, gpui::Styled::bg)
            .when(fill.is_none(), |row| {
                row.hover(move |style| style.bg(colors.hover_panel))
            })
            // One click opens, as in the pull request and issue lists; the keys move the
            // cursor without opening. Ctrl+click: the thread's page on GitHub, the list stays.
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.focus_handle.focus(window, cx);
                this.cursor = Some(row_key.clone());
                if event.modifiers().secondary(cx) {
                    this.open_on_github(cx);
                } else {
                    this.open(window, cx);
                }
                cx.notify();
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    // The list takes focus first, so the menu gives it back when it closes;
                    // the press stops here, or the list would take it again from the menu.
                    this.focus_handle.focus(window, cx);
                    window.prevent_default();
                    cx.stop_propagation();
                    this.open_row_menu(menu_key.clone(), event.position, window, cx);
                }),
            )
            .child(
                // The unread dot's column is kept on read rows, so titles line up.
                div()
                    .flex()
                    .flex_none()
                    .justify_center()
                    .w(metrics::STATUS_DOT)
                    .when(unread, |dot| {
                        dot.child(
                            div()
                                .debug_selector(move || format!("inbox-unread-{position}"))
                                .size(metrics::STATUS_DOT)
                                .rounded_full()
                                .bg(colors.accent_solid),
                        )
                    }),
            )
            .child(div().flex_none().child(leading))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .type_style(typography.md())
                            .child(TitleText::new(
                                thread.thread.subject.title.clone(),
                                typography.md(),
                                if unread {
                                    colors.text_primary
                                } else {
                                    colors.text_secondary
                                },
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .min_w_0()
                            .whitespace_nowrap()
                            .type_style(typography.sm())
                            .font_features(Typography::tabular_features())
                            .text_color(meta_color)
                            .children(meta),
                    ),
            )
            .child(Self::row_actions(&key, position, at_cursor, &group, cx))
            .into_any_element()
    }

    /// A row's buttons: shown on hover, and always on the cursor row.
    fn row_actions(
        key: &ThreadKey,
        position: usize,
        at_cursor: bool,
        group: &SharedString,
        cx: &mut Context<'_, Self>,
    ) -> impl IntoElement {
        let button = |name: &str, icon: IconName, tooltip: &'static str| {
            IconButton::new(
                SharedString::from(format!("inbox-row-{position}-{name}")),
                icon,
            )
            .size(IconButtonSize::Sm)
            .tooltip(tooltip, None)
        };
        let on = |key: &ThreadKey, act: fn(&mut Self, &mut Context<'_, Self>)| {
            let key = key.clone();
            cx.listener(move |this: &mut Self, event: &ClickEvent, _, cx| {
                // The second click of a double click may meet the row that moved up.
                if event.click_count() > 1 {
                    return;
                }
                // A row's button acts on that row, whatever is selected.
                this.cursor = Some(key.clone());
                this.selected.clear();
                act(this, cx);
            })
        };
        div()
            .id(("inbox-row-actions", position))
            // A button's click ends here: the row under it must not also open.
            .on_click(|_, _, cx| cx.stop_propagation())
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .when(!at_cursor, |actions| {
                actions
                    .opacity(0.)
                    .group_hover(group.clone(), |style| style.opacity(1.))
            })
            .child(button("done", IconName::Check, "Done").on_click(on(key, Self::done)))
            .child(
                button("read", IconName::MailOpen, "Mark as read")
                    .on_click(on(key, Self::mark_read)),
            )
            .child(
                button("save", IconName::Bookmark, "Save for later").on_click(on(key, Self::save)),
            )
            .child(
                button("unsubscribe", IconName::BellOff, "Unsubscribe")
                    .on_click(on(key, |this, cx| this.set_subscribed(false, cx))),
            )
            .child(
                button("github", IconName::ExternalLink, "Open on GitHub")
                    .on_click(on(key, Self::open_on_github)),
            )
    }

    /// List row `index`: a section title or a thread, a pixel apart.
    fn render_entry(
        &self,
        index: usize,
        window: &Window,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let inner = match self.entries.get(index) {
            Some(Entry::Header(title)) => ListHeader::new(title.clone()).into_any_element(),
            Some(Entry::Thread(position)) => {
                let thread = self.inbox.as_ref().and_then(|inbox| {
                    let index = self.listing.0.get(*position)?;
                    inbox.read(cx).threads().get(*index).cloned()
                });
                match thread {
                    Some(thread) => {
                        let focused = self.focus_handle.contains_focused(window, cx);
                        self.render_row(&thread, *position, focused, now(), cx)
                    }
                    None => div().into_any_element(),
                }
            }
            None => div().into_any_element(),
        };
        div().px_2().pb_px().child(inner).into_any_element()
    }

    fn render_list(&self, _: &Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .id("inbox-list")
            .relative()
            .size_full()
            .py_1()
            .child(
                list(
                    self.list.clone(),
                    cx.processor(|this, index: usize, window, cx| {
                        this.render_entry(index, window, cx)
                    }),
                )
                .size_full(),
            )
            .child(ScrollbarOverlay::for_list("inbox-scrollbar", self.list.clone()).persistent())
    }

    fn render_body(&self, window: &Window, cx: &mut Context<'_, Self>) -> AnyElement {
        let Some(inbox) = &self.inbox else {
            return self.render_message(
                &states::body(
                    0,
                    0,
                    false,
                    self.filter.view,
                    false,
                    Some(&lycoris_state::InboxProblem::NoAccount),
                ),
                cx,
            );
        };
        let model = inbox.read(cx);
        let problem = model.problem(cx);
        let listed = model.threads().len();
        let loading = model.is_loading(cx);
        let synced_at = model.synced_at(cx);
        let shown = self.shown(cx).len();
        let narrowed = self.filter.reason.is_some() || self.filter.repository.is_some();
        let body = states::body(
            listed,
            shown,
            narrowed,
            self.filter.view,
            loading,
            problem.as_ref(),
        );
        match body {
            Body::Rows => {
                let banner = problem
                    .as_ref()
                    .and_then(|problem| states::banner(problem, synced_at))
                    .map(|words| {
                        let banner = Banner::new("inbox-banner", words.tone, words.text);
                        match words.action {
                            Some(ProblemAction::Retry) => banner.action(
                                github_status::RETRY,
                                cx.listener(|this, _: &ClickEvent, _, cx| this.refresh(cx)),
                            ),
                            Some(ProblemAction::Authorize(url)) => {
                                banner.primary_action(github_status::AUTHORIZE, move |_, _, cx| {
                                    github_status::open_web(&url, cx);
                                })
                            }
                            None => banner,
                        }
                    });
                let write_error = self.write_error.clone().map(|message| {
                    Banner::new("inbox-write-error", lycoris_ui::Tone::Danger, message).on_dismiss(
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.write_error = None;
                            cx.notify();
                        }),
                    )
                });
                div()
                    .flex()
                    .flex_col()
                    .size_full()
                    .children(banner)
                    .children(write_error)
                    .child(
                        // `Menu` gives the list ↑/↓, Home and End; `InboxList` (nearer the
                        // focus) wins for Enter and the letter keys.
                        div().key_context("Menu").flex_1().min_h_0().child(
                            div()
                                .id("inbox-list-focus")
                                .key_context("InboxList")
                                .track_focus(&self.focus_handle)
                                .on_action(cx.listener(
                                    |this, _: &menu_actions::SelectNext, _, cx| {
                                        this.move_cursor(
                                            |from, _| from.map_or(0, |index| index + 1),
                                            false,
                                            cx,
                                        );
                                    },
                                ))
                                .on_action(cx.listener(
                                    |this, _: &menu_actions::SelectPrevious, _, cx| {
                                        this.move_cursor(
                                            |from, _| {
                                                from.map_or(0, |index| index.saturating_sub(1))
                                            },
                                            false,
                                            cx,
                                        );
                                    },
                                ))
                                .on_action(cx.listener(
                                    |this, _: &menu_actions::SelectFirst, _, cx| {
                                        this.move_cursor(|_, _| 0, false, cx);
                                    },
                                ))
                                .on_action(cx.listener(
                                    |this, _: &menu_actions::SelectLast, _, cx| {
                                        this.move_cursor(|_, len| len, false, cx);
                                    },
                                ))
                                .on_action(cx.listener(|this, _: &ExtendNext, _, cx| {
                                    this.move_cursor(
                                        |from, _| from.map_or(0, |index| index + 1),
                                        true,
                                        cx,
                                    );
                                }))
                                .on_action(cx.listener(|this, _: &ExtendPrevious, _, cx| {
                                    this.move_cursor(
                                        |from, _| from.map_or(0, |index| index.saturating_sub(1)),
                                        true,
                                        cx,
                                    );
                                }))
                                .on_action(
                                    cx.listener(|this, _: &Open, window, cx| this.open(window, cx)),
                                )
                                .on_action(cx.listener(|this, _: &Done, _, cx| this.done(cx)))
                                .on_action(
                                    cx.listener(|this, _: &MarkRead, _, cx| this.mark_read(cx)),
                                )
                                .on_action(cx.listener(|this, _: &Save, _, cx| this.save(cx)))
                                .on_action(cx.listener(|this, _: &Unsubscribe, _, cx| {
                                    this.set_subscribed(false, cx);
                                }))
                                .on_action(cx.listener(|this, _: &Subscribe, _, cx| {
                                    this.set_subscribed(true, cx);
                                }))
                                .on_action(cx.listener(|this, _: &ToggleSelect, _, cx| {
                                    this.toggle_select(cx);
                                }))
                                .on_action(cx.listener(|this, _: &OpenOnGitHub, _, cx| {
                                    this.open_on_github(cx);
                                }))
                                .on_action(cx.listener(|this, _: &ContextMenu, window, cx| {
                                    this.open_row_menu_from_keyboard(window, cx);
                                }))
                                .size_full()
                                .child(self.render_list(window, cx)),
                        ),
                    )
                    .into_any_element()
            }
            Body::Loading => Placeholder::spinner("inbox-loading", "inbox-spinner")
                .track_focus(&self.focus_handle)
                .into_any_element(),
            message @ Body::Message { .. } => self.render_message(&message, cx),
        }
    }

    fn render_message(&self, body: &Body, cx: &mut Context<'_, Self>) -> AnyElement {
        let Body::Message {
            selector,
            title,
            description,
            button,
        } = body
        else {
            return div().into_any_element();
        };
        let selector = *selector;
        let button = button.clone().map(|button| match button {
            states::Button::SignIn => Button::new("inbox-sign-in", "Sign in")
                .primary()
                .on_click(|_, window, cx| window.dispatch_action(Box::new(SignIn), cx))
                .into_any_element(),
            states::Button::Authorize(url) => {
                Button::new("inbox-authorize", github_status::AUTHORIZE)
                    .primary()
                    .on_click(move |_, _, cx| github_status::open_web(&url, cx))
                    .into_any_element()
            }
            states::Button::Retry => Button::new("inbox-retry", github_status::RETRY)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.refresh(cx)))
                .into_any_element(),
            states::Button::ClearFilters => Button::new("inbox-clear-filters", "Clear filters")
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.clear_filters(cx)))
                .into_any_element(),
        });
        let empty = EmptyState::new(title.clone()).description(description.clone());
        let empty = match button {
            Some(button) => empty.action(button),
            None => empty,
        };
        Placeholder::new(selector, empty)
            .track_focus(&self.focus_handle)
            .into_any_element()
    }

    fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(inbox) = &self.inbox {
            inbox.update(cx, Inbox::refresh);
        }
    }
}

impl Focusable for InboxScreen {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.root_focus.clone()
    }
}

impl Render for InboxScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let content = match (&self.dashboard, self.segment) {
            (Some(dashboard), Segment::PullRequests) => div()
                .flex_1()
                .min_h_0()
                .child(dashboard.clone())
                .into_any_element(),
            _ => div()
                .flex()
                .flex_1()
                .min_h_0()
                .child(self.render_filters(window, cx))
                .child(
                    // As wide as the pull request lists' band at most, centred in what the
                    // filter column leaves: on a wide window a row's buttons stay near its
                    // title.
                    div()
                        .debug_selector(|| "inbox-body".into())
                        .flex_1()
                        .min_w_0()
                        .max_w(metrics::CONVERSATION_PAGE_MAX_WIDTH)
                        .mx_auto()
                        .h_full()
                        .child(self.render_body(window, cx)),
                )
                .into_any_element(),
        };
        let row_menu = self
            .row_menu
            .as_ref()
            .map(|(at, menu)| popover_at(*at, menu.clone()));
        div()
            .id("inbox")
            .key_context("Inbox")
            .track_focus(&self.root_focus)
            .size_full()
            .flex()
            .flex_col()
            .on_action(cx.listener(|this, _: &Refresh, _, cx| {
                if this.segment == Segment::Notifications {
                    this.refresh(cx);
                } else if let Some(dashboard) = &this.dashboard {
                    dashboard.update(cx, Dashboard::refresh);
                }
            }))
            .child(self.render_header(cx))
            .child(content)
            .children(row_menu)
    }
}
