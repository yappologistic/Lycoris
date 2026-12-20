//! The sidebar: the global destinations on top, the repository list, the current repository's
//! screens and its GitHub screens, and the footer destinations, or the same destinations as an
//! icon rail.
//!
//! Rows come only from registered screens ([`Screen::sidebar_entry`]): a destination gets
//! its row in the same change that adds its screen, so no row exists without behaviour.
//! Rows sort by [`SidebarEntry::rank`](crate::SidebarEntry::rank) within their group and show
//! their screen's count ([`Screen::sidebar_badge`]) as the shell last read it ([`badges`]): the
//! sidebar never reads a count's source while drawing (`Shell::badges_changed`).
//!
//! A group shows only the screens that are available ([`Screen::is_available`]), and a
//! group with none shows nothing, label included: the Repository group needs an active
//! repository (as on first run), the GitHub group also needs that repository to
//! have a GitHub remote with an account for its host. The Top group (Inbox) is global
//! and always shown.
//!
//! The footer destinations and the account row stay at the bottom; the rows above them scroll
//! when the window is too short for all of them ([`screen_rows`]). When the keyboard cursor
//! moves onto a row scrolled out of view, the rows scroll just enough to show it, once per move
//! ([`SidebarScroll`]), so the wheel can still scroll away from it.
//!
//! The sidebar is the first pane F6 visits (`panes`). While it has focus, a keyboard cursor
//! (↑/↓, Enter) moves over its rows, drawn as the focus ring around the row; [`screens`] lists
//! the rows in that order.

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    AnyElement, App, Bounds, Context, Div, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, ScrollHandle, Stateful, StatefulInteractiveElement as _,
    Styled as _, Window, canvas, div, point, prelude::FluentBuilder as _,
};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{NavLabel, NavRow, StyledExt as _};

use super::{Shell, SidebarMode};
use crate::AppState;
use crate::screens::{Screen, SidebarBadge, SidebarGroup};

/// The scroll position of the rows above the footer, and whether the keyboard cursor's row
/// should be scrolled into view on the next frame. Cheap to clone; clones share both.
#[derive(Clone, Default)]
pub(super) struct SidebarScroll {
    handle: ScrollHandle,
    reveal: Rc<Cell<bool>>,
}

impl SidebarScroll {
    /// Asks the next frame to scroll the cursor's row into view (after a keyboard move).
    pub(super) fn reveal_cursor(&self) {
        self.reveal.set(true);
    }

    /// An empty element over the cursor's row that, when a reveal was asked for, scrolls the
    /// rows so the row is wholly in view, then redraws. It reads the row's bounds after
    /// layout, so it works for any row height and density.
    fn revealer(&self) -> impl IntoElement {
        let scroll = self.clone();
        canvas(
            move |row: Bounds<Pixels>, window: &mut Window, _: &mut App| {
                if !scroll.reveal.replace(false) {
                    return;
                }
                let view = scroll.handle.bounds();
                let offset = scroll.handle.offset();
                let shift = if row.top() < view.top() {
                    view.top() - row.top()
                } else if row.bottom() > view.bottom() {
                    view.bottom() - row.bottom()
                } else {
                    return;
                };
                scroll.handle.set_offset(point(offset.x, offset.y + shift));
                window.refresh();
            },
            |_, (), _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }
}

/// The keyboard cursor's row while drawing the rows, and the scroll that reveals it.
struct Cursor {
    screen: Option<Screen>,
    scroll: SidebarScroll,
}

/// The groups, top to bottom.
const GROUPS: [SidebarGroup; 4] = [
    SidebarGroup::Top,
    SidebarGroup::Repository,
    SidebarGroup::GitHub,
    SidebarGroup::Footer,
];

/// The screens the sidebar lists, top to bottom: every group's available screens.
pub(super) fn screens(cx: &App) -> Vec<Screen> {
    GROUPS
        .into_iter()
        .flat_map(|group| group_screens(group, cx))
        .collect()
}

/// The available screens registered in `group`, by rank.
fn group_screens(group: SidebarGroup, cx: &App) -> Vec<Screen> {
    let mut entries: Vec<_> = Screen::ALL
        .iter()
        .filter_map(|&screen| Some((screen, screen.sidebar_entry()?)))
        .filter(|(screen, entry)| entry.group == group && screen.is_available(cx))
        .collect();
    entries.sort_by_key(|(_, entry)| entry.rank);
    entries.into_iter().map(|(screen, _)| screen).collect()
}

/// Every sidebar screen's badge, in sidebar order, read from the sources. Never called while
/// drawing (see the module docs).
pub(super) fn badges(cx: &App) -> Vec<(Screen, Option<SidebarBadge>)> {
    [
        SidebarGroup::Top,
        SidebarGroup::Repository,
        SidebarGroup::GitHub,
        SidebarGroup::Footer,
    ]
    .into_iter()
    .flat_map(|group| group_screens(group, cx))
    .map(|screen| (screen, screen.sidebar_badge(cx)))
    .collect()
}

/// Draws the sidebar in `mode` with `current` selected and the keyboard cursor on `cursor`.
pub(super) fn render(
    mode: SidebarMode,
    current: Screen,
    cursor: Option<Screen>,
    badges: &[(Screen, Option<SidebarBadge>)],
    scroll: &SidebarScroll,
    cx: &mut Context<'_, Shell>,
) -> AnyElement {
    let sidebar = div()
        .debug_selector(|| "sidebar".into())
        .flex()
        .flex_col()
        .flex_none()
        .pt_1()
        .pb_2();
    let cursor = &Cursor {
        screen: cursor,
        scroll: scroll.clone(),
    };
    let no_repositories = AppState::global(cx)
        .workspace
        .read(cx)
        .repositories()
        .is_empty();
    match mode {
        SidebarMode::Expanded => sidebar
            .w(metrics::SIDEBAR_WIDTH)
            .px_2()
            .child(
                screen_rows(scroll)
                    .children(destination_rows(
                        SidebarGroup::Top,
                        current,
                        cursor,
                        badges,
                        cx,
                    ))
                    .when(no_repositories, |rows| rows.child(no_repositories_yet(cx)))
                    .children(group(
                        SidebarGroup::Repository,
                        "Repository",
                        current,
                        cursor,
                        badges,
                        cx,
                    ))
                    .children(group(
                        SidebarGroup::GitHub,
                        "GitHub",
                        current,
                        cursor,
                        badges,
                        cx,
                    )),
            )
            .children(destination_rows(
                SidebarGroup::Footer,
                current,
                cursor,
                badges,
                cx,
            ))
            // The account row: the accounts feature draws it.
            .children(crate::accounts::account_row(cx))
            .into_any_element(),
        SidebarMode::Rail => sidebar
            .w(metrics::SIDEBAR_RAIL_WIDTH)
            .items_center()
            .gap_0p5()
            .child(
                screen_rows(scroll)
                    .w_full()
                    .items_center()
                    .gap_0p5()
                    .children(rail_rows(SidebarGroup::Top, current, cursor, badges, cx))
                    .children(rail_rows(
                        SidebarGroup::Repository,
                        current,
                        cursor,
                        badges,
                        cx,
                    ))
                    .children(rail_rows(SidebarGroup::GitHub, current, cursor, badges, cx)),
            )
            .children(rail_rows(SidebarGroup::Footer, current, cursor, badges, cx))
            .children(crate::accounts::account_row(cx))
            .into_any_element(),
    }
}

/// The part of the sidebar above the footer: it takes the height the footer leaves and
/// scrolls when its rows do not fit (a short window, a taller density), so the footer and the
/// account row always stay whole above the status bar. When the rows fit it draws them exactly
/// where a plain column would.
fn screen_rows(scroll: &SidebarScroll) -> Stateful<Div> {
    div()
        .id("sidebar-screens")
        .debug_selector(|| "sidebar-screens".into())
        .track_scroll(&scroll.handle)
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
}

/// The repository list's place while no repository is added: "None yet". The
/// repositories feature draws the list once there is one.
fn no_repositories_yet(cx: &Context<'_, Shell>) -> impl IntoElement {
    let theme = cx.theme();
    div().mt_1().child(NavLabel::new("Repositories")).child(
        div()
            .px_2()
            .pt_0p5()
            .type_style(theme.typography.sm())
            .text_color(theme.colors.text_tertiary)
            .child("None yet"),
    )
}

/// A labelled group of destinations, or nothing when no screen of that group exists.
fn group(
    group: SidebarGroup,
    label: &'static str,
    current: Screen,
    cursor: &Cursor,
    badges: &[(Screen, Option<SidebarBadge>)],
    cx: &mut Context<'_, Shell>,
) -> Option<impl IntoElement> {
    let rows = destination_rows(group, current, cursor, badges, cx);
    (!rows.is_empty()).then(|| {
        div()
            .debug_selector(move || format!("sidebar-group-{label}"))
            .mt_3()
            .child(NavLabel::new(label))
            .children(rows)
    })
}

/// The icon-only rows of `group` for the rail.
fn rail_rows(
    group: SidebarGroup,
    current: Screen,
    cursor: &Cursor,
    badges: &[(Screen, Option<SidebarBadge>)],
    cx: &mut Context<'_, Shell>,
) -> Vec<AnyElement> {
    rows(group, current, cursor, true, badges, cx)
}

/// The rows of every available screen registered in `group`, by rank.
fn destination_rows(
    group: SidebarGroup,
    current: Screen,
    cursor: &Cursor,
    badges: &[(Screen, Option<SidebarBadge>)],
    cx: &mut Context<'_, Shell>,
) -> Vec<AnyElement> {
    rows(group, current, cursor, false, badges, cx)
}

/// The rows of `group`, as full rows or rail icons, the one under `cursor` ringed.
fn rows(
    group: SidebarGroup,
    current: Screen,
    cursor: &Cursor,
    rail: bool,
    badges: &[(Screen, Option<SidebarBadge>)],
    cx: &mut Context<'_, Shell>,
) -> Vec<AnyElement> {
    let ring = cx.theme().colors.accent_focus;
    group_screens(group, cx)
        .into_iter()
        .filter_map(|screen| Some((screen, screen.sidebar_entry()?)))
        .map(|(screen, entry)| {
            let badge = badges
                .iter()
                .find(|(shown, _)| *shown == screen)
                .and_then(|(_, badge)| *badge);
            let row = NavRow::new(("nav", screen as usize), entry.icon, entry.label)
                .selected(screen == current)
                .rail(rail)
                .count(badge.map(|badge| badge.count))
                .alert(badge.is_some_and(|badge| badge.alert))
                .on_click(cx.listener(move |shell, _, window, cx| {
                    shell.navigate(screen, window, cx);
                }));
            div()
                .debug_selector(move || format!("nav-{screen:?}"))
                .relative()
                .child(row)
                .when(cursor.screen == Some(screen), |wrapper| {
                    wrapper
                        .child(
                            div()
                                .debug_selector(|| "sidebar-cursor".into())
                                .absolute()
                                .top_0()
                                .left_0()
                                .size_full()
                                .rounded(metrics::RADIUS_MD)
                                .border(metrics::FOCUS_RING_WIDTH)
                                .border_color(ring),
                        )
                        // Footer rows sit below the scrolling rows and are always in view.
                        .when(group != SidebarGroup::Footer, |wrapper| {
                            wrapper.child(cursor.scroll.revealer())
                        })
                })
                .into_any_element()
        })
        .collect()
}
