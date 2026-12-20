//! Sidebar navigation rows, expanded and in the collapsed rail.

use gpui::{
    Context, IntoElement, Modifiers, ParentElement as _, Render, Styled as _, TestAppContext,
    Window, div, point, px,
};
use lycoris_assets::IconName;
use lycoris_ui::NavRow;

use crate::support::{ClickCounter, init};

/// An expanded row above a rail row, both in a 240 px column at the top-left corner.
struct Sidebar {
    clicks: [ClickCounter; 2],
}

impl Render for Sidebar {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        let [expanded, rail] = &self.clicks;
        div()
            .w(px(240.))
            .flex()
            .flex_col()
            .child(
                NavRow::new("expanded", IconName::Settings, "Settings")
                    .on_click(expanded.handler()),
            )
            .child(
                NavRow::new("rail", IconName::Settings, "Settings")
                    .rail(true)
                    .selected(true)
                    .on_click(rail.handler()),
            )
    }
}

#[gpui::test]
fn the_rail_row_is_an_icon_sized_square(cx: &mut TestAppContext) {
    init(cx);
    let clicks: [ClickCounter; 2] = Default::default();
    let shared = clicks.clone();
    let (_, cx) = cx.add_window_view(move |_, _| Sidebar { clicks: shared });
    cx.run_until_parked();

    // The expanded row spans the column; the rail row is only 28 px wide.
    cx.simulate_click(point(px(200.), px(14.)), Modifiers::none());
    cx.simulate_click(point(px(14.), px(42.)), Modifiers::none());
    cx.simulate_click(point(px(200.), px(42.)), Modifiers::none());

    let counts: Vec<usize> = clicks.iter().map(ClickCounter::count).collect();
    assert_eq!(counts, [1, 1]);
}
