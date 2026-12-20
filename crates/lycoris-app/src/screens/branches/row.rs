//! How the branch switcher and the Branches screen draw a list row: the
//! name in the code font, ahead/behind against the upstream as 12 px arrows with tabular counts, and the age
//! of the last commit; section headers that fold.

use bstr::ByteSlice as _;
use gpui::{
    AnyElement, App, ClickEvent, ElementId, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_git::{Branch, BranchKind, Tag, UpstreamState};
use lycoris_theme::{ActiveTheme as _, Colors, Typography, metrics};
use lycoris_ui::{Icon, ListHeader, ListRow, RowSelection, StyledExt as _, Surface};

use super::sections::Section;
use crate::clock::Age;

/// Seconds since the Unix epoch, now.
pub(crate) fn now_seconds() -> i64 {
    crate::clock::now()
}

/// The colour of the metadata a row draws itself (ages, "gone"), readable on every fill the
/// row can show: `text.secondary` when selected, as [`ListRow`] draws its secondary
/// text; at rest, tertiary unless the surface's hover fill would make it too faint (raised
/// surfaces).
fn meta_color(surface: Surface, selection: RowSelection, colors: &Colors) -> Hsla {
    match selection {
        RowSelection::None => {
            colors.meta_text_on(&[surface.background(colors), surface.hover(colors)])
        }
        RowSelection::Focused | RowSelection::Unfocused => colors.text_secondary,
    }
}

/// "↑2 ↓1" against the upstream, "gone" when it was deleted, nothing without one.
fn upstream_state(branch: &Branch, meta: Hsla, cx: &App) -> Option<AnyElement> {
    upstream_counts(branch.upstream.as_ref()?.state, "gone", meta, cx)
}

/// How a branch relates to its upstream, as rows show it: arrows with tabular counts
/// ("↑2 ↓1", zero counts left out), `gone` in `meta` when the upstream was deleted, nothing
/// when they are level. Also the repository switcher's rows.
pub(crate) fn upstream_counts(
    state: UpstreamState,
    gone: &'static str,
    meta: Hsla,
    cx: &App,
) -> Option<AnyElement> {
    let colors = cx.theme().colors;
    let counts = match state {
        UpstreamState::Gone => {
            return Some(
                div()
                    .debug_selector(|| "upstream-gone".into())
                    .text_color(meta)
                    .child(gone)
                    .into_any_element(),
            );
        }
        UpstreamState::Tracking(counts) => counts,
    };
    if counts.ahead == 0 && counts.behind == 0 {
        return None;
    }
    let count = |icon: IconName, value: usize| {
        div()
            .flex()
            .items_center()
            .child(
                Icon::new(icon)
                    .size(metrics::ICON_XS)
                    .color(colors.icon_default),
            )
            .child(value.to_string())
    };
    Some(
        div()
            .flex()
            .items_center()
            .gap_1()
            .font_features(Typography::tabular_features())
            .text_color(colors.text_secondary)
            .when(counts.ahead > 0, |row| {
                row.child(
                    div()
                        .debug_selector(move || format!("upstream-ahead-{}", counts.ahead))
                        .child(count(IconName::ArrowUp, counts.ahead)),
                )
            })
            .when(counts.behind > 0, |row| {
                row.child(
                    div()
                        .debug_selector(move || format!("upstream-behind-{}", counts.behind))
                        .child(count(IconName::ArrowDown, counts.behind)),
                )
            })
            .into_any_element(),
    )
}

/// The trailing column of a branch row: the pull request's badge, the upstream
/// state, then the last commit's age.
fn branch_trailing(
    branch: &Branch,
    badge: Option<AnyElement>,
    now: i64,
    meta: Hsla,
    cx: &App,
) -> impl IntoElement {
    let theme = cx.theme();
    div()
        .flex()
        .items_center()
        .gap_2()
        .type_style(theme.typography.sm())
        .children(badge)
        .children(upstream_state(branch, meta, cx))
        .child(
            div()
                .font_features(Typography::tabular_features())
                .text_color(meta)
                .child(Age::short("branch-age", branch.last_commit_time).seen_at(now)),
        )
}

/// The row of `branch`. Remote branches show their name without the remote, which their
/// section names.
pub(crate) fn branch_row(
    id: impl Into<ElementId>,
    branch: &Branch,
    remote_prefix: Option<&str>,
    selection: RowSelection,
    surface: Surface,
    now: i64,
    cx: &App,
) -> ListRow {
    let meta = meta_color(surface, selection, &cx.theme().colors);
    let trailing = branch_trailing(branch, None, now, meta, cx);
    row_with(id, branch, remote_prefix, selection, surface, trailing)
}

/// [`branch_row`] on a panel with the branch's pull request `badge` before the upstream
/// state: the Branches screen's rows.
pub(crate) fn badged_branch_row(
    id: impl Into<ElementId>,
    branch: &Branch,
    remote_prefix: Option<&str>,
    selection: RowSelection,
    now: i64,
    badge: Option<AnyElement>,
    cx: &App,
) -> ListRow {
    let surface = Surface::Panel;
    let meta = meta_color(surface, selection, &cx.theme().colors);
    let trailing = branch_trailing(branch, badge, now, meta, cx);
    row_with(id, branch, remote_prefix, selection, surface, trailing)
}

/// A branch's row with `trailing` at its right end.
fn row_with(
    id: impl Into<ElementId>,
    branch: &Branch,
    remote_prefix: Option<&str>,
    selection: RowSelection,
    surface: Surface,
    trailing: impl IntoElement,
) -> ListRow {
    let name = branch.name.to_string();
    let label = match (branch.kind, remote_prefix) {
        (BranchKind::Remote, Some(prefix)) => name
            .strip_prefix(prefix)
            .and_then(|rest| rest.strip_prefix('/'))
            .map_or(name.clone(), str::to_owned),
        _ => name,
    };
    let icon = if branch.is_head {
        IconName::Check
    } else {
        IconName::GitBranch
    };
    ListRow::new(id)
        .surface(surface)
        .icon(icon)
        .label(label)
        .code_label()
        .trailing(trailing)
        .selection(selection)
}

/// The row of `tag`: its name, and the annotation's first line.
pub(crate) fn tag_row(
    id: impl Into<ElementId>,
    tag: &Tag,
    selection: RowSelection,
    surface: Surface,
) -> ListRow {
    let row = ListRow::new(id)
        .surface(surface)
        .icon(IconName::Tag)
        .label(tag.name.to_string())
        .code_label()
        .selection(selection);
    match tag
        .annotation
        .as_ref()
        .and_then(|annotation| annotation.message.lines().next().map(<[u8]>::to_vec))
    {
        Some(first) if !first.is_empty() => {
            row.secondary(String::from_utf8_lossy(&first).into_owned())
        }
        _ => row,
    }
}

/// The "Create branch “x” from main" row.
pub(crate) fn create_row(
    id: impl Into<ElementId>,
    name: &str,
    from: &str,
    selection: RowSelection,
    surface: Surface,
) -> ListRow {
    ListRow::new(id)
        .surface(surface)
        .icon(IconName::Plus)
        .label(format!("Create branch “{name}”"))
        .secondary(format!("from {from}"))
        .selection(selection)
}

/// A section header; collapsible ones show a chevron and fold on click.
pub(crate) fn section_header(
    id: impl Into<ElementId>,
    section: &Section,
    count: usize,
    collapsed: bool,
    on_toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let colors = cx.theme().colors;
    let label: SharedString = format!("{} {count}", section.title()).into();
    if !section.is_collapsible() {
        return ListHeader::new(section.title()).into_any_element();
    }
    let chevron = if collapsed {
        IconName::ChevronRight
    } else {
        IconName::ChevronDown
    };
    div()
        .id(id)
        .flex()
        .items_center()
        .cursor_pointer()
        .child(ListHeader::new(label))
        .child(
            Icon::new(chevron)
                .size(metrics::ICON_XS)
                .color(colors.icon_default),
        )
        .on_click(on_toggle)
        .into_any_element()
}
