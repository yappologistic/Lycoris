//! [`Dashboard`]: the pull request dashboard, the Inbox's "Pull requests" segment.
//!
//! A sections column (200 px) lists the searches: "Needs your review", "Yours", "Assigned to
//! you", "Mentioned", then the saved queries, each with its count; the selected section's
//! rows fill the rest, the user's own pull requests grouped under "Ready to merge", "Changes
//! requested", "Checks failing" and "Waiting". Every section is one GraphQL search across the
//! account's repositories ([`DashboardScope`]), revalidated on show and focus and every five
//! minutes while shown; [`Dashboard::refresh`] asks again at once (F5, a new notification).
//!
//! Keys: in the sections column ↑/↓ change the section; in the rows ↑/↓ select and Enter
//! opens the detail; Ctrl+Tab and Ctrl+Shift+Tab move between the sections from either. "Save a
//! query" and the pencil of a saved section open [`SavedQueryDialog`].

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollStrategy, SharedString,
    Styled as _, Subscription, UniformListScrollHandle, WeakEntity, Window, div, uniform_list,
};
use lycoris_assets::IconName;
use lycoris_git::RemoteRepo;
use lycoris_github::PullRow;
use lycoris_state::DashboardScope;
use lycoris_store::SavedQuery;
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{
    Button, ButtonSize, IconButton, NavRow, RowSelection, StyledExt as _, menu_actions,
};

use super::saved::SavedQueryDialog;
use super::sections::{Item, Section, items};
use crate::AppState;
use crate::github_status::{self, Body};
use crate::panes::Pane;
use crate::pull_requests::OpenPullRequest;
use crate::screens::pull_requests::list::actions::{NextTab, Open, PreviousTab};
use crate::screens::pull_requests::list::feed::{FeedChanged, PullFeed};
use crate::screens::pull_requests::list::row::PullRequestRow;
use crate::screens::pull_requests::list::states;
use crate::screens::pull_requests::list::view::LIST_CONTEXT;
use crate::shell::Refresh;

/// The key context of the sections column.
const SECTIONS_CONTEXT: &str = "PullRequestSections";

/// One section and its rows.
struct SectionFeed {
    section: Section,
    feed: Entity<PullFeed<DashboardScope>>,
    _subscription: Subscription,
}

/// The pull request dashboard.
pub struct Dashboard {
    focus: FocusHandle,
    sections_focus: FocusHandle,
    /// The host searched: the first account's.
    host: Option<String>,
    sections: Vec<SectionFeed>,
    current: usize,
    /// The current section's lines.
    items: Vec<Item>,
    /// The selected row, by node id.
    selected: Option<String>,
    scroll: UniformListScrollHandle,
    shown: bool,
    _subscriptions: Vec<Subscription>,
}

impl std::fmt::Debug for Dashboard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Dashboard")
            .field("host", &self.host)
            .field("sections", &self.sections.len())
            .field("current", &self.current)
            .finish_non_exhaustive()
    }
}

impl Dashboard {
    /// The dashboard of the first signed-in account's host, its sections cached first.
    pub fn new(_window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let state = AppState::global(cx);
        let session = state.session.clone();
        let settings = state.settings.clone();
        let subscriptions = vec![
            cx.observe(&session, |this, _, cx| this.sync_sections(cx)),
            cx.observe(&settings, |this, _, cx| this.sync_sections(cx)),
        ];
        let mut dashboard = Dashboard {
            focus: cx.focus_handle(),
            sections_focus: cx.focus_handle(),
            host: None,
            sections: Vec::new(),
            current: 0,
            items: Vec::new(),
            selected: None,
            scroll: UniformListScrollHandle::new(),
            shown: false,
            _subscriptions: subscriptions,
        };
        dashboard.sync_sections(cx);
        dashboard
    }

    /// Starts (`true`) or stops polling the sections' searches. Drawing the dashboard shows
    /// it; the host calls this with `false` when it switches the dashboard away.
    pub fn set_shown(&mut self, shown: bool, cx: &mut Context<'_, Self>) {
        if self.shown == shown {
            return;
        }
        self.shown = shown;
        for section in &self.sections {
            section
                .feed
                .update(cx, |feed, cx| feed.set_shown(shown, cx));
        }
    }

    /// Asks GitHub for every section now (F5, a notification arrived).
    pub fn refresh(&mut self, cx: &mut Context<'_, Self>) {
        for section in &self.sections {
            section.feed.update(cx, PullFeed::refresh);
        }
    }

    /// The sections' titles, in order.
    pub fn section_labels(&self) -> Vec<String> {
        self.sections
            .iter()
            .map(|section| section.section.label())
            .collect()
    }

    /// The rows of the current section in the order drawn (headings left out).
    pub fn visible_rows<'a>(&self, cx: &'a App) -> Vec<&'a PullRow> {
        let Some(section) = self.sections.get(self.current) else {
            return Vec::new();
        };
        let rows = section.feed.read(cx).rows();
        self.items
            .iter()
            .filter_map(|item| match item {
                Item::Row(index) => rows.get(*index),
                Item::Heading(..) => None,
            })
            .collect()
    }

    /// Shows the section at `index`.
    pub fn select_section(&mut self, index: usize, cx: &mut Context<'_, Self>) {
        if index < self.sections.len() && index != self.current {
            self.current = index;
            self.selected = None;
            self.scroll.scroll_to_item(0, ScrollStrategy::Top);
            self.rebuild_items(cx);
        }
    }

    /// Makes one feed per section of the first account's host and the saved queries,
    /// keeping the feeds of sections that did not change.
    fn sync_sections(&mut self, cx: &mut Context<'_, Self>) {
        let host = AppState::global(cx)
            .session
            .read(cx)
            .accounts()
            .first()
            .map(|account| account.key.host.clone());
        let saved: Vec<SavedQuery> = AppState::global(cx)
            .settings
            .read(cx)
            .settings()
            .github
            .saved_queries
            .clone();
        let wanted = match &host {
            Some(_) => Section::all(&saved),
            None => Vec::new(),
        };
        let host_changed = host != self.host;
        self.host.clone_from(&host);
        let unchanged = !host_changed
            && wanted.len() == self.sections.len()
            && wanted
                .iter()
                .zip(&self.sections)
                .all(|(section, feed)| *section == feed.section);
        if unchanged {
            return;
        }
        let mut old = std::mem::take(&mut self.sections);
        let current = old.get(self.current).map(|feed| feed.section.clone());
        let shown = self.shown;
        for section in wanted {
            let reuse = if host_changed {
                None
            } else {
                old.iter()
                    .position(|feed| feed.section.search() == section.search())
                    .map(|index| old.remove(index))
            };
            let feed = match (reuse, &host) {
                (Some(mut existing), _) => {
                    existing.section = section;
                    existing
                }
                (None, Some(host)) => {
                    let scope = DashboardScope::new(host.clone(), section.search());
                    let feed = cx.new(|cx| {
                        let mut feed = PullFeed::new(scope, cx);
                        feed.set_shown(shown, cx);
                        feed
                    });
                    let subscription =
                        cx.subscribe(&feed, |this, _, FeedChanged, cx| this.rebuild_items(cx));
                    SectionFeed {
                        section,
                        feed,
                        _subscription: subscription,
                    }
                }
                (None, None) => continue,
            };
            self.sections.push(feed);
        }
        self.current = current
            .and_then(|current| {
                self.sections
                    .iter()
                    .position(|feed| feed.section.search() == current.search())
            })
            .unwrap_or(0);
        self.rebuild_items(cx);
    }

    fn rebuild_items(&mut self, cx: &mut Context<'_, Self>) {
        self.items = match self.sections.get(self.current) {
            Some(section) => items(section.feed.read(cx).rows(), section.section.groups_mine()),
            None => Vec::new(),
        };
        if self.selected_position(cx).is_none() {
            self.selected = None;
        }
        cx.notify();
    }

    fn row_at(&self, position: usize, cx: &App) -> Option<PullRow> {
        let Item::Row(index) = self.items.get(position)? else {
            return None;
        };
        self.sections
            .get(self.current)?
            .feed
            .read(cx)
            .rows()
            .get(*index)
            .cloned()
    }

    fn selected_position(&self, cx: &App) -> Option<usize> {
        let selected = self.selected.as_ref()?;
        (0..self.items.len()).find(|position| {
            self.row_at(*position, cx)
                .is_some_and(|row| &row.id == selected)
        })
    }

    fn step(&mut self, down: bool, cx: &mut Context<'_, Self>) {
        let rows: Vec<usize> = (0..self.items.len())
            .filter(|position| matches!(self.items.get(*position), Some(Item::Row(_))))
            .collect();
        let (Some(first), Some(last)) = (rows.first().copied(), rows.last().copied()) else {
            return;
        };
        let next = match (self.selected_position(cx), down) {
            (None, true) => first,
            (None, false) => last,
            (Some(current), true) => rows
                .iter()
                .copied()
                .find(|position| *position > current)
                .unwrap_or(current),
            (Some(current), false) => rows
                .iter()
                .rev()
                .copied()
                .find(|position| *position < current)
                .unwrap_or(current),
        };
        if let Some(row) = self.row_at(next, cx) {
            self.selected = Some(row.id);
            self.scroll.scroll_to_item(next, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn step_section(&mut self, down: bool, cx: &mut Context<'_, Self>) {
        let count = self.sections.len();
        if count == 0 {
            return;
        }
        let next = if down {
            (self.current + 1).min(count - 1)
        } else {
            self.current.saturating_sub(1)
        };
        self.select_section(next, cx);
    }

    /// Ctrl+Tab and Ctrl+Shift+Tab: the next or previous section, wrapping around.
    fn cycle_section(&mut self, forward: bool, cx: &mut Context<'_, Self>) {
        let count = self.sections.len();
        if count == 0 {
            return;
        }
        let next = if forward {
            (self.current + 1) % count
        } else {
            (self.current + count - 1) % count
        };
        self.select_section(next, cx);
    }

    fn open_selected(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let position = self.selected_position(cx).or_else(|| {
            (0..self.items.len()).find(|position| self.row_at(*position, cx).is_some())
        });
        if let Some(position) = position {
            self.open_at(position, window, cx);
        }
    }

    fn open_at(&mut self, position: usize, window: &mut Window, cx: &mut Context<'_, Self>) {
        let (Some(row), Some(host)) = (self.row_at(position, cx), self.host.clone()) else {
            return;
        };
        self.selected = Some(row.id.clone());
        let repo = RemoteRepo {
            host,
            owner: row.repo.owner.clone(),
            name: row.repo.name.clone(),
        };
        if let Some(section) = self.sections.get(self.current) {
            section
                .feed
                .update(cx, |feed, cx| feed.mark_viewed(&repo, row.number, cx));
        }
        window.dispatch_action(
            Box::new(OpenPullRequest {
                repo,
                number: row.number,
            }),
            cx,
        );
        cx.notify();
    }

    fn render_sections(&self, window: &mut Window, cx: &mut Context<'_, Self>) -> AnyElement {
        let colors = cx.theme().colors;
        let this = cx.entity().downgrade();
        let rows = self.sections.iter().enumerate().map(|(index, section)| {
            let count = section
                .feed
                .read(cx)
                .total(cx)
                .map(|total| usize::try_from(total).unwrap_or(usize::MAX));
            let this = this.clone();
            NavRow::new(
                ("pr-dashboard-section", index),
                section.section.icon(),
                section.section.label(),
            )
            .selected(index == self.current)
            .count(count)
            .on_click(move |_, _, cx| {
                update(&this, cx, |dashboard, cx| {
                    dashboard.select_section(index, cx);
                });
            })
        });
        let saved_index = match self.sections.get(self.current).map(|feed| &feed.section) {
            Some(Section::Saved { index, .. }) => Some(*index),
            _ => None,
        };
        let edit = saved_index.map(|index| {
            IconButton::new("pr-dashboard-edit-query", IconName::Pencil)
                .tooltip("Edit saved query", None)
                .on_click(move |_, window, cx| SavedQueryDialog::open(Some(index), window, cx))
        });
        let focused = self.sections_focus.contains_focused(window, cx);
        div()
            .id("pr-dashboard-sections")
            .key_context(SECTIONS_CONTEXT)
            .track_focus(&self.sections_focus)
            .on_action(cx.listener(|this, _: &menu_actions::SelectNext, _, cx| {
                this.step_section(true, cx);
            }))
            .on_action(
                cx.listener(|this, _: &menu_actions::SelectPrevious, _, cx| {
                    this.step_section(false, cx);
                }),
            )
            .flex()
            .flex_col()
            .flex_none()
            .gap_0p5()
            .w(metrics::DASHBOARD_SECTIONS_WIDTH)
            .h_full()
            .p_2()
            .border_r(metrics::HAIRLINE)
            .border_color(if focused {
                colors.accent_focus
            } else {
                colors.border_subtle
            })
            .children(rows)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .pt_2()
                    .child(
                        // Labelled, not a lone "+".
                        Button::new("pr-dashboard-save-query", "Save query")
                            .ghost()
                            .size(ButtonSize::Sm)
                            .icon(IconName::Plus)
                            .on_click(|_, window, cx| SavedQueryDialog::open(None, window, cx)),
                    )
                    .children(edit),
            )
            .into_any_element()
    }

    fn body(&self, cx: &App) -> Body {
        if self.host.is_none() {
            return Body::SignedOut;
        }
        let Some(section) = self.sections.get(self.current) else {
            return Body::Loading;
        };
        let feed = section.feed.read(cx);
        github_status::body(
            feed.rows().len(),
            feed.has_value(cx),
            feed.is_loading(cx),
            feed.problem(cx),
        )
    }

    fn render_main(&self, window: &mut Window, cx: &mut Context<'_, Self>) -> AnyElement {
        let body = match self.body(cx) {
            Body::Rows => self.render_rows(window, cx),
            Body::Loading => github_status::skeleton(
                "pull-list-loading",
                github_status::SkeletonColumn::Parent,
                cx,
            ),
            Body::Empty => github_status::empty(
                "pull-list-empty",
                self.sections
                    .get(self.current)
                    .map_or("", |section| section.section.empty_text()),
                None,
                None,
            ),
            Body::SignedOut => states::signed_out("pr-dashboard-sign-in"),
            Body::NoAccess => states::no_access("these pull requests"),
            Body::Problem(problem) => {
                let this = cx.entity().downgrade();
                github_status::problem_state(
                    "pull-list-problem",
                    "pr-dashboard-retry",
                    &problem,
                    move |_, cx| update(&this, cx, Self::refresh),
                )
            }
        };
        let banner = self.current_feed().and_then(|feed| {
            let feed = feed.read(cx);
            if feed.rows().is_empty() {
                return None;
            }
            let this = cx.entity().downgrade();
            let banner = github_status::banner(
                "pr-dashboard-banner",
                feed.problem(cx)?,
                feed.synced_at(cx),
                move |_, cx| update(&this, cx, Self::refresh),
            )?;
            Some(div().px_3().pt_2().child(banner))
        });
        div()
            .id("pr-dashboard-rows")
            .key_context(LIST_CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &menu_actions::SelectNext, _, cx| this.step(true, cx)))
            .on_action(
                cx.listener(|this, _: &menu_actions::SelectPrevious, _, cx| {
                    this.step(false, cx);
                }),
            )
            .on_action(cx.listener(|this, _: &Open, window, cx| this.open_selected(window, cx)))
            .debug_selector(|| "pr-dashboard-rows".into())
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            // The pull request lists' band: at most this wide, centred in what the sections
            // column leaves, so a row's right column stays near its title.
            .max_w(metrics::CONVERSATION_PAGE_MAX_WIDTH)
            .mx_auto()
            .h_full()
            .children(banner)
            .child(div().flex_1().min_h_0().px_2().py_1().child(body))
            .into_any_element()
    }

    fn current_feed(&self) -> Option<&Entity<PullFeed<DashboardScope>>> {
        self.sections.get(self.current).map(|section| &section.feed)
    }

    fn render_rows(&self, window: &mut Window, cx: &mut Context<'_, Self>) -> AnyElement {
        let focused = self.focus.contains_focused(window, cx);
        let feed = self.current_feed().cloned();
        let footer = feed.as_ref().is_some_and(|feed| {
            let feed = feed.read(cx);
            feed.has_more(cx) || feed.more_error().is_some()
        });
        let count = self.items.len() + usize::from(footer);
        let dashboard = cx.entity();
        uniform_list("pr-dashboard-list", count, move |range, _, cx| {
            dashboard.update(cx, |dashboard, cx| {
                let selected = dashboard.selected_position(cx);
                let rows: Vec<AnyElement> = range
                    .clone()
                    .map(|position| dashboard.render_item(position, selected, focused, cx))
                    .collect();
                if footer
                    && range.end >= count
                    && let Some(feed) = feed.clone()
                {
                    cx.defer(move |cx| feed.update(cx, PullFeed::load_more));
                }
                rows
            })
        })
        .track_scroll(&self.scroll)
        .size_full()
        .into_any_element()
    }

    fn render_item(
        &self,
        position: usize,
        selected: Option<usize>,
        focused: bool,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        match self.items.get(position) {
            Some(Item::Heading(group, count)) => div()
                .flex()
                .items_end()
                .gap_2()
                .h(cx.theme().two_line_row_height())
                .px_2()
                .pb_2()
                .type_style(theme.typography.sm_medium())
                .text_color(theme.colors.text_secondary)
                .child(group.label())
                .child(
                    div()
                        .text_color(theme.colors.text_tertiary)
                        .child(SharedString::from(count.to_string())),
                )
                .into_any_element(),
            Some(Item::Row(_)) => {
                let Some(row) = self.row_at(position, cx) else {
                    return div().into_any_element();
                };
                let unread = self
                    .current_feed()
                    .is_some_and(|feed| feed.read(cx).is_unread(&row));
                let selection = match (selected == Some(position), focused) {
                    (false, _) => RowSelection::None,
                    (true, true) => RowSelection::Focused,
                    (true, false) => RowSelection::Unfocused,
                };
                let this = cx.entity().downgrade();
                PullRequestRow::new(("pr-dashboard-row", position), &row)
                    .show_repo(true)
                    .selection(selection)
                    .unread(unread)
                    .on_click(move |_, window, cx| {
                        if let Some(this) = this.upgrade() {
                            this.update(cx, |dashboard, cx| {
                                dashboard.open_at(position, window, cx);
                            });
                        }
                    })
                    .into_any_element()
            }
            None => {
                let error = self
                    .current_feed()
                    .and_then(|feed| feed.read(cx).more_error().map(str::to_owned));
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .h(cx.theme().two_line_row_height())
                    .type_style(theme.typography.sm())
                    .text_color(theme.colors.text_tertiary)
                    .child(error.unwrap_or_else(|| "Loading more…".to_owned()))
                    .into_any_element()
            }
        }
    }
}

/// Runs `f` on the dashboard behind `this`, if it still exists.
fn update(
    this: &WeakEntity<Dashboard>,
    cx: &mut App,
    f: impl FnOnce(&mut Dashboard, &mut Context<'_, Dashboard>),
) {
    if let Some(this) = this.upgrade() {
        this.update(cx, f);
    }
}

impl Dashboard {
    /// The dashboard's panes for F6: the sections column, then the pull requests.
    pub(crate) fn panes(&self) -> Vec<Pane> {
        vec![
            Pane::new("Sections", self.sections_focus.clone()),
            Pane::new("Pull requests", self.focus.clone()),
        ]
    }
}

impl Focusable for Dashboard {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Dashboard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        if !self.shown {
            let entity = cx.entity();
            cx.defer(move |cx| entity.update(cx, |dashboard, cx| dashboard.set_shown(true, cx)));
        }
        let main = self.render_main(window, cx);
        let content = if self.host.is_some() {
            div()
                .flex()
                .size_full()
                .child(self.render_sections(window, cx))
                .child(main)
        } else {
            div().size_full().child(main)
        };
        div()
            .id("pr-dashboard")
            .debug_selector(|| "pr-dashboard".into())
            .size_full()
            .on_action(cx.listener(|this, _: &Refresh, _, cx| {
                this.refresh(cx);
                cx.propagate();
            }))
            .on_action(cx.listener(|this, _: &NextTab, _, cx| this.cycle_section(true, cx)))
            .on_action(cx.listener(|this, _: &PreviousTab, _, cx| this.cycle_section(false, cx)))
            .child(content)
    }
}
