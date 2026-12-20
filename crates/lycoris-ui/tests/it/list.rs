//! `ListRow`, `ListHeader` and the `menu::*` list navigation bindings.

use gpui::{
    Context, FocusHandle, IntoElement, Modifiers, ParentElement as _, Render, Styled as _,
    TestAppContext, Window, div, point, prelude::*, px,
};
use lycoris_ui::{ListHeader, ListRow, RowHeight, RowSelection, Surface, menu_actions};

use crate::support::{ClickCounter, init};

/// Three rows stacked from the top-left corner, 300 px wide: an enabled standard row, a
/// disabled row and a palette-height row, each counting its clicks.
struct Rows {
    clicks: [ClickCounter; 3],
}

impl Render for Rows {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        let [enabled, disabled, palette] = &self.clicks;
        div()
            .w(px(300.))
            .flex()
            .flex_col()
            .child(ListHeader::new("Recent"))
            .child(
                ListRow::new("enabled")
                    .label("main")
                    .on_click(enabled.handler()),
            )
            .child(
                ListRow::new("disabled")
                    .label("gone")
                    .disabled(true)
                    .on_click(disabled.handler()),
            )
            .child(
                ListRow::new("palette")
                    .height(RowHeight::Palette)
                    .surface(Surface::Raised)
                    .label("Fetch")
                    .secondary("origin")
                    .selection(RowSelection::Focused)
                    .on_click(palette.handler()),
            )
    }
}

#[gpui::test]
fn rows_report_clicks_unless_disabled(cx: &mut TestAppContext) {
    init(cx);
    let clicks: [ClickCounter; 3] = Default::default();
    let shared = clicks.clone();
    let (_, cx) = cx.add_window_view(move |_, _| Rows { clicks: shared });
    cx.run_until_parked();

    // Header 28, then rows of 28, 28 and 36: centres at 42, 70 and 102.
    for y in [42., 70., 102.] {
        cx.simulate_click(point(px(150.), px(y)), Modifiers::none());
    }

    let counts: Vec<usize> = clicks.iter().map(ClickCounter::count).collect();
    assert_eq!(counts, [1, 0, 1], "the disabled row must swallow its click");
}

/// A focused list in the `Menu` key context that records which navigation actions arrive.
struct MenuHost {
    focus: FocusHandle,
    log: Vec<&'static str>,
}

impl Render for MenuHost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .key_context("Menu")
            .track_focus(&self.focus)
            .on_action(
                cx.listener(|this, _: &menu_actions::SelectNext, _, _| this.log.push("next")),
            )
            .on_action(cx.listener(|this, _: &menu_actions::SelectPrevious, _, _| {
                this.log.push("previous");
            }))
            .on_action(
                cx.listener(|this, _: &menu_actions::SelectFirst, _, _| this.log.push("first")),
            )
            .on_action(
                cx.listener(|this, _: &menu_actions::SelectLast, _, _| this.log.push("last")),
            )
            .on_action(
                cx.listener(|this, _: &menu_actions::Confirm, _, _| this.log.push("confirm")),
            )
            .on_action(cx.listener(|this, _: &menu_actions::Cancel, _, _| this.log.push("cancel")))
            .size_full()
    }
}

#[gpui::test]
fn menu_context_binds_list_navigation(cx: &mut TestAppContext) {
    init(cx);
    let (host, cx) = cx.add_window_view(|_, cx| MenuHost {
        focus: cx.focus_handle(),
        log: Vec::new(),
    });
    cx.update(|window, cx| {
        let focus = host.read(cx).focus.clone();
        window.focus(&focus, cx);
    });

    cx.simulate_keystrokes("down up home end pageup pagedown enter escape");

    let log = host.read_with(cx, |host, _| host.log.clone());
    assert_eq!(
        log,
        [
            "next", "previous", "first", "last", "first", "last", "confirm", "cancel"
        ]
    );
}

/// One row with far more text than its 300 px list can show.
struct LongRow {
    clicks: ClickCounter,
}

impl Render for LongRow {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div().w(px(300.)).flex().flex_col().child(
            ListRow::new("long")
                .icon(lycoris_assets::IconName::Folder)
                .label("a-file-name-much-longer-than-the-list-is-wide.rs")
                .secondary("crates/lycoris-graph/src/layout/lanes/and/more/directories")
                .on_click(self.clicks.handler()),
        )
    }
}

#[gpui::test]
fn long_text_truncates_instead_of_widening_the_row(cx: &mut TestAppContext) {
    init(cx);
    let clicks = ClickCounter::default();
    let shared = clicks.clone();
    let (_, cx) = cx.add_window_view(move |_, _| LongRow { clicks: shared });
    cx.run_until_parked();

    // The row ends at the list's edge: a click past it hits nothing.
    cx.simulate_click(point(px(450.), px(14.)), Modifiers::none());
    assert_eq!(clicks.count(), 0, "the row grew past its 300 px list");
    cx.simulate_click(point(px(290.), px(14.)), Modifiers::none());
    assert_eq!(clicks.count(), 1);
}
