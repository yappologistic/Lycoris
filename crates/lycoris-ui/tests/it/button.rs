//! Buttons: mouse clicks, keyboard activation, Tab order, the inert states, and focus that
//! stays put when a click removes the button.

use gpui::{
    Context, FocusHandle, InteractiveElement as _, IntoElement, Modifiers, ParentElement as _,
    Render, Styled as _, TestAppContext, VisualTestContext, Window, div, point,
    prelude::FluentBuilder as _, px,
};
use lycoris_assets::IconName;
use lycoris_ui::{Button, IconButton};

use crate::support::{ClickCounter, init, press, tab};

/// Five controls stacked in 40 px rows from the top-left corner: a primary button, a
/// disabled button, a loading button, a secondary button and an icon button.
struct Buttons {
    clicks: [ClickCounter; 5],
}

impl Render for Buttons {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        let [primary, disabled, loading, secondary, icon] = &self.clicks;
        let row = || div().h(px(40.)).flex();
        div()
            .flex()
            .flex_col()
            .child(
                row().child(
                    Button::new("primary", "Commit")
                        .primary()
                        .on_click(primary.handler()),
                ),
            )
            .child(
                row().child(
                    Button::new("disabled", "Push")
                        .disabled(true)
                        .on_click(disabled.handler()),
                ),
            )
            .child(
                row().child(
                    Button::new("loading", "Fetch")
                        .loading(true)
                        .on_click(loading.handler()),
                ),
            )
            .child(row().child(Button::new("secondary", "Cancel").on_click(secondary.handler())))
            .child(
                row().child(
                    IconButton::new("icon", IconName::Settings)
                        .tooltip("Settings", Some("Ctrl+,".into()))
                        .on_click(icon.handler()),
                ),
            )
    }
}

fn setup(cx: &mut TestAppContext) -> ([ClickCounter; 5], &mut VisualTestContext) {
    init(cx);
    let clicks: [ClickCounter; 5] = Default::default();
    let shared = clicks.clone();
    let (_, cx) = cx.add_window_view(move |_, _| Buttons { clicks: shared });
    cx.run_until_parked();
    (clicks, cx)
}

fn counts(clicks: &[ClickCounter]) -> Vec<usize> {
    clicks.iter().map(ClickCounter::count).collect()
}

#[gpui::test]
fn clicks_reach_enabled_buttons_only(cx: &mut TestAppContext) {
    let (clicks, cx) = setup(cx);

    // Each control starts at the row's left edge; 6 px in is inside every one of them.
    for row in 0..5 {
        let y = 40. * f32::from(u8::try_from(row).unwrap_or_default()) + 14.;
        cx.simulate_click(point(px(6.), px(y)), Modifiers::none());
    }

    assert_eq!(
        counts(&clicks),
        [1, 0, 0, 1, 1],
        "disabled and loading buttons are inert"
    );
}

#[gpui::test]
fn tab_skips_inert_buttons_and_enter_or_space_activates(cx: &mut TestAppContext) {
    let (clicks, cx) = setup(cx);

    tab(cx);
    press(cx, "enter");
    assert_eq!(
        counts(&clicks),
        [1, 0, 0, 0, 0],
        "Tab lands on the primary button first"
    );

    // The disabled and loading buttons are not Tab stops.
    tab(cx);
    press(cx, "space");
    assert_eq!(counts(&clicks), [1, 0, 0, 1, 0]);

    tab(cx);
    press(cx, "enter");
    assert_eq!(counts(&clicks), [1, 0, 0, 1, 1]);
}

/// A focusable list with a button that disappears once clicked, as a toast's action or a
/// popover's choice does.
struct Vanishing {
    list: FocusHandle,
    shown: bool,
}

impl Render for Vanishing {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        div()
            .size_full()
            .child(div().track_focus(&self.list).h(px(40.)))
            .when(self.shown, |host| {
                host.child(Button::new("toast-undo", "Undo").on_click(move |_, _, cx| {
                    this.update(cx, |host, cx| {
                        host.shown = false;
                        cx.notify();
                    })
                    .ok();
                }))
            })
    }
}

#[gpui::test]
fn a_click_acts_without_taking_focus_so_removing_the_button_keeps_it(cx: &mut TestAppContext) {
    init(cx);
    let (host, cx) = cx.add_window_view(|_, cx| Vanishing {
        list: cx.focus_handle(),
        shown: true,
    });
    let list = host.read_with(cx, |host, _| host.list.clone());
    cx.update(|window, cx| window.focus(&list, cx));
    cx.run_until_parked();

    // Buttons are found by their id.
    let bounds = cx
        .debug_bounds("toast-undo")
        .expect("the button is drawn under its id");
    cx.simulate_click(bounds.center(), Modifiers::none());

    assert!(!host.read_with(cx, |host, _| host.shown), "the click ran");
    assert!(
        cx.update(|window, _| list.is_focused(window)),
        "the list keeps focus, so its keys go on working"
    );
}

/// A page column 40 px in from the window's left edge, starting with a flush back link (a
/// small ghost with a leading chevron) and a flush label-only ghost, each above an ordinary
/// copy of itself.
struct FlushColumn {
    back: ClickCounter,
}

impl Render for FlushColumn {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        let back = || {
            Button::new("back", "Pull requests")
                .ghost()
                .size(lycoris_ui::ButtonSize::Sm)
                .icon(IconName::ChevronLeft)
        };
        let more = || Button::new("more", "Show more").ghost();
        let row = |button: Button| div().flex().child(button);
        div()
            .pl(px(40.))
            .flex()
            .flex_col()
            .items_start()
            .child(row(back().flush().on_click(self.back.handler())))
            .child(row(Button::new("back-inset", "Pull requests")
                .ghost()
                .size(lycoris_ui::ButtonSize::Sm)
                .icon(IconName::ChevronLeft)))
            .child(row(more().flush()))
            .child(row(Button::new("more-inset", "Show more").ghost()))
    }
}

/// A flush button hangs its padding and border into the margin (and a leading chevron the
/// blank space left of its ink), so what it shows starts on the column's edge; its box, and
/// with it the hit area, keeps its size, and a click on the hanging part still reaches it.
#[gpui::test]
fn a_flush_button_lines_its_content_up_with_the_column_and_keeps_its_hit_area(
    cx: &mut TestAppContext,
) {
    init(cx);
    let clicks = ClickCounter::default();
    let shared = clicks.clone();
    let (_, cx) = cx.add_window_view(move |_, _| FlushColumn { back: shared });
    cx.run_until_parked();
    let bounds = |selector: &'static str, cx: &mut VisualTestContext| {
        cx.debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is drawn"))
    };
    let column = px(40.);
    let (back, back_inset) = (bounds("back", cx), bounds("back-inset", cx));
    let (more, more_inset) = (bounds("more", cx), bounds("more-inset", cx));

    // The ordinary buttons start on the column; their content is inset by padding + border.
    assert_eq!(back_inset.left(), column);
    assert_eq!(more_inset.left(), column);
    // Flush: 8 px padding + 1 px border + the chevron's 5 px of blank grid, and 10 + 1.
    assert_eq!(back.left(), column - px(8. + 1. + 5.));
    assert_eq!(more.left(), column - px(10. + 1.));
    assert_eq!(
        back.size, back_inset.size,
        "the back link keeps its hit area"
    );
    assert_eq!(
        more.size, more_inset.size,
        "the label-only ghost keeps its hit area"
    );

    // The part hanging into the margin is still the button.
    cx.simulate_click(
        point(back.left() + px(2.), back.center().y),
        Modifiers::none(),
    );
    assert_eq!(clicks.count(), 1);
}
