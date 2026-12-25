//! One cell of the blame gutter: the commit a line was last changed in.
//!
//! The first line of a run (consecutive lines of one commit) carries the commit's short id,
//! its author and the change's age; the lines under it only the age bar, so a run reads as
//! one block. Hovering a line shows the commit's summary. The runs of the commit under the
//! cursor are raised from the others. The bar at the left edge is stronger the newer the
//! change. A line the blame has not reached yet has an empty cell.
//!
//! Cells are built by the code view for the rows it draws and for no others (see
//! `lycoris_ui::CodeGutter`): nothing here runs for a row off screen.

use bstr::ByteSlice as _;
use gpui::{
    AnyElement, App, Entity, InteractiveElement as _, IntoElement as _, MouseButton,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, div,
    prelude::FluentBuilder as _,
};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{HoverFill as _, StyledExt as _, Tooltip};

use super::BlameSheet;
use super::runs::age_strength;
use crate::clock::{self, Age};

/// How many characters of a commit id the gutter shows.
pub(super) const SHORT_ID: usize = 7;

/// The gutter cell of 0-based line `row`.
pub(super) fn cell(sheet: &Entity<BlameSheet>, row: usize, cx: &App) -> AnyElement {
    let this = sheet.read(cx);
    let Some(chunk) = this.attribution.chunk_at(row) else {
        return div().size_full().into_any_element();
    };
    let commit = chunk.commit.clone();
    let starts_run = this.attribution.starts_run(row);
    let of_cursor = this.cursor_commit == Some(commit.oid);
    let theme = cx.theme();
    let colors = theme.colors;
    let typography = &theme.typography;
    let now = clock::now();
    let bar = colors
        .text_secondary
        .opacity(age_strength(commit.author_time, now));
    // The commit of the cursor's line stands out in every run it has.
    let label = if of_cursor {
        colors.text_primary
    } else {
        colors.text_secondary
    };
    // Under its first line a run has no label (it may be scrolled away), so the tooltip
    // there names the commit as well.
    let summary = commit.summary.to_str_lossy();
    let summary = if starts_run {
        SharedString::from(summary.into_owned())
    } else {
        SharedString::from(format!(
            "{summary} ({}, {})",
            commit.oid.short(SHORT_ID),
            commit.author.to_str_lossy()
        ))
    };
    let weak = sheet.downgrade();
    let for_menu = weak.clone();
    div()
        .id(("blame-cell", row))
        .debug_selector(move || format!("blame-cell-{row}"))
        .relative()
        .flex()
        .items_center()
        .size_full()
        .gap_2()
        .pl(metrics::BLAME_AGE_BAR_WIDTH + metrics::DIFF_LINE_NUMBER_PADDING)
        .pr(metrics::DIFF_LINE_NUMBER_PADDING)
        .when(of_cursor, |cell| cell.bg(colors.sel_panel))
        .hover_fill(colors.hover_panel)
        .when(starts_run && row > 0, |cell| {
            cell.border_t(metrics::HAIRLINE)
                .border_color(colors.border_subtle)
        })
        .tooltip(move |window, cx| Tooltip::builder(summary.clone(), None)(window, cx))
        // A press here picks the commit; it does not start a text selection in the row.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, window, cx| {
            weak.update(cx, |sheet, cx| sheet.show_commit_at(row, window, cx))
                .ok();
        })
        .on_mouse_down(MouseButton::Right, move |event, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
            for_menu
                .update(cx, |sheet, cx| {
                    sheet.open_gutter_menu(row, event.position, window, cx);
                })
                .ok();
        })
        .child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .w(metrics::BLAME_AGE_BAR_WIDTH)
                .bg(bar),
        )
        .when(starts_run, |cell| {
            cell.child(
                div()
                    .flex_none()
                    .font_family(typography.code_family.clone())
                    .type_style(typography.code_sm())
                    .text_color(label)
                    .child(commit.oid.short(SHORT_ID)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .type_style(typography.sm())
                    .text_color(label)
                    .child(commit.author.to_str_lossy().into_owned()),
            )
            .child(
                div()
                    .flex_none()
                    .type_style(typography.sm())
                    .text_color(colors.text_tertiary)
                    .child(Age::short("age", commit.author_time).seen_at(now)),
            )
        })
        .into_any_element()
}
