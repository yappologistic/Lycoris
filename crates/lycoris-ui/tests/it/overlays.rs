//! Dialogs, toasts and banners: their keys, clicks and dismissal.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    App, AppContext as _, ClickEvent, Context, Entity, Focusable as _, InteractiveElement as _,
    IntoElement, Modifiers, MouseDownEvent, MouseUpEvent, ParentElement as _, Render, Styled as _,
    TestAppContext, VisualTestContext, WeakEntity, Window, div, point, px,
};
use lycoris_ui::{
    Banner, Button, CheckState, Checkbox, Dialog, Segmented, Select, TextInput, Toast, Tone,
};

use crate::support::{ClickCounter, init, press, tab};

/// A full-window host showing a dialog with one text field and a Cancel button.
struct DialogHost {
    field: Entity<TextInput>,
    confirmed: ClickCounter,
    cancelled: ClickCounter,
    cancel_button: ClickCounter,
}

impl Render for DialogHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        let confirmed = self.confirmed.handler();
        let cancelled = self.cancelled.handler();
        div().size_full().child(
            Dialog::new("rename", "Rename branch")
                .on_confirm(move |window, cx| confirmed(&ClickEvent::default(), window, cx))
                .on_cancel(move |window, cx| cancelled(&ClickEvent::default(), window, cx))
                .child(self.field.clone())
                .footer(Button::new("cancel", "Cancel").on_click(self.cancel_button.handler())),
        )
    }
}

fn dialog_setup(cx: &mut TestAppContext) -> (Entity<DialogHost>, &mut VisualTestContext) {
    init(cx);
    let (host, cx) = cx.add_window_view(|window, cx| DialogHost {
        field: cx.new(|cx| TextInput::new(window, cx)),
        confirmed: ClickCounter::default(),
        cancelled: ClickCounter::default(),
        cancel_button: ClickCounter::default(),
    });
    cx.run_until_parked();
    (host, cx)
}

fn counts(host: &Entity<DialogHost>, cx: &mut VisualTestContext) -> (usize, usize, usize) {
    host.read_with(cx, |host, _| {
        (
            host.confirmed.count(),
            host.cancelled.count(),
            host.cancel_button.count(),
        )
    })
}

#[gpui::test]
fn enter_and_escape_in_a_field_reach_the_dialog(cx: &mut TestAppContext) {
    let (host, cx) = dialog_setup(cx);
    let field = host.read_with(cx, |host, _| host.field.clone());
    cx.update(|window, cx| window.focus(&field.focus_handle(cx), cx));
    cx.run_until_parked();

    cx.simulate_keystrokes("enter");
    assert_eq!(counts(&host, cx), (1, 0, 0));
    cx.simulate_keystrokes("escape");
    assert_eq!(counts(&host, cx), (1, 1, 0));
}

#[gpui::test]
fn the_scrim_cancels_but_the_sheet_does_not(cx: &mut TestAppContext) {
    let (host, cx) = dialog_setup(cx);
    let size = cx.update(|window, _| window.viewport_size());

    // The sheet is centred; its middle holds the field, which takes the click.
    cx.simulate_click(point(size.width / 2., size.height / 2.), Modifiers::none());
    assert_eq!(counts(&host, cx), (0, 0, 0));

    cx.simulate_click(point(px(4.), px(4.)), Modifiers::none());
    assert_eq!(counts(&host, cx), (0, 1, 0));
}

#[gpui::test]
fn footer_buttons_work_from_the_keyboard(cx: &mut TestAppContext) {
    let (host, cx) = dialog_setup(cx);

    // Tab reaches the field first, then the Cancel button.
    tab(cx);
    tab(cx);
    press(cx, "space");
    assert_eq!(counts(&host, cx).2, 1);
}

/// A button behind a dialog that holds one control of every focusable kind: a field, a
/// checkbox, a select, a segmented control, and Cancel and OK buttons.
struct FormDialogHost {
    field: Entity<TextInput>,
    check: CheckState,
    choice: Option<usize>,
    segment: usize,
    /// Presses of: the button behind the scrim, Cancel, OK; and the dialog's own Enter.
    behind: ClickCounter,
    cancel: ClickCounter,
    ok: ClickCounter,
    confirmed: ClickCounter,
}

/// A handler that updates the host with `apply` and redraws it.
fn set<T: 'static>(
    host: &WeakEntity<FormDialogHost>,
    apply: fn(&mut FormDialogHost, T),
) -> impl Fn(T, &mut Window, &mut App) + 'static {
    let host = host.clone();
    move |value, _, cx| {
        host.update(cx, |host, cx| {
            apply(host, value);
            cx.notify();
        })
        .ok();
    }
}

impl Render for FormDialogHost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let this = cx.entity().downgrade();
        let confirmed = self.confirmed.handler();
        div()
            .size_full()
            .child(Button::new("behind", "Behind").on_click(self.behind.handler()))
            .child(
                Dialog::new("form", "Create branch")
                    .on_confirm(move |window, cx| confirmed(&ClickEvent::default(), window, cx))
                    .child(self.field.clone())
                    .child(
                        Checkbox::new("switch", self.check)
                            .label("Switch to it")
                            .on_change(set(&this, |host, state| host.check = state)),
                    )
                    .child(
                        Select::new("upstream")
                            .placeholder("Upstream")
                            .option("origin")
                            .option("fork")
                            .selected(self.choice)
                            .on_select(set(&this, |host, index| host.choice = Some(index))),
                    )
                    .child(
                        Segmented::new("source")
                            .segment("Branch")
                            .segment("Commit")
                            .selected(self.segment)
                            .on_select(set(&this, |host, index| host.segment = index)),
                    )
                    .footer(Button::new("cancel", "Cancel").on_click(self.cancel.handler()))
                    .footer(
                        Button::new("ok", "Create")
                            .primary()
                            .on_click(self.ok.handler()),
                    ),
            )
    }
}

/// The presses of the button behind, Cancel, OK, and the dialog's Enter.
fn presses(host: &Entity<FormDialogHost>, cx: &mut VisualTestContext) -> [usize; 4] {
    host.read_with(cx, |host, _| {
        [
            host.behind.count(),
            host.cancel.count(),
            host.ok.count(),
            host.confirmed.count(),
        ]
    })
}

#[gpui::test]
fn tab_walks_the_dialog_controls_in_order_and_never_leaves_it(cx: &mut TestAppContext) {
    init(cx);
    let (host, cx) = cx.add_window_view(|window, cx| FormDialogHost {
        field: cx.new(|cx| TextInput::new(window, cx)),
        check: CheckState::Unchecked,
        choice: None,
        segment: 0,
        behind: ClickCounter::default(),
        cancel: ClickCounter::default(),
        ok: ClickCounter::default(),
        confirmed: ClickCounter::default(),
    });
    let field = host.read_with(cx, |host, _| host.field.clone());
    cx.update(|window, cx| window.focus(&field.focus_handle(cx), cx));
    cx.run_until_parked();

    // Field → checkbox: Space toggles it.
    cx.simulate_keystrokes("tab");
    press(cx, "space");
    assert_eq!(
        host.read_with(cx, |host, _| host.check),
        CheckState::Checked
    );

    // → select: Enter opens its list instead of confirming the dialog; Enter picks.
    cx.simulate_keystrokes("tab");
    press(cx, "enter");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    assert_eq!(host.read_with(cx, |host, _| host.choice), Some(0));
    assert_eq!(
        presses(&host, cx),
        [0, 0, 0, 0],
        "Enter on the select never confirms"
    );

    // → segmented control: the arrows move it.
    cx.run_until_parked();
    cx.simulate_keystrokes("tab right");
    assert_eq!(host.read_with(cx, |host, _| host.segment), 1);

    // → Cancel: Enter activates the focused button, not the dialog's confirm.
    cx.simulate_keystrokes("tab");
    press(cx, "enter");
    assert_eq!(presses(&host, cx), [0, 1, 0, 0]);

    // → OK, then around to the field again, skipping the button behind the scrim.
    cx.simulate_keystrokes("tab");
    press(cx, "space");
    cx.simulate_keystrokes("tab");
    cx.simulate_input("x");
    assert_eq!(field.read_with(cx, |field, _| field.text().to_owned()), "x");
    assert_eq!(presses(&host, cx), [0, 1, 1, 0]);

    // Shift+Tab goes back the same way: from the field to OK.
    cx.simulate_keystrokes("shift-tab");
    press(cx, "enter");
    assert_eq!(presses(&host, cx), [0, 1, 2, 0]);
}

/// A toast with an action above a banner with an action and a dismiss button.
struct FeedbackHost {
    undo: ClickCounter,
    pull: ClickCounter,
    dismiss: ClickCounter,
}

impl Render for FeedbackHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .w(px(640.))
            .flex()
            .flex_col()
            .child(
                Banner::new(
                    "rejected",
                    Tone::Danger,
                    "Push rejected: origin has 2 new commits.",
                )
                .action("Pull", self.pull.handler())
                .on_dismiss(self.dismiss.handler()),
            )
            .child(
                Toast::new("discarded", "Discarded changes to 3 files")
                    .action("Undo", self.undo.handler()),
            )
    }
}

#[gpui::test]
fn banner_and_toast_actions_activate(cx: &mut TestAppContext) {
    init(cx);
    let (host, cx) = cx.add_window_view(|_, _| FeedbackHost {
        undo: ClickCounter::default(),
        pull: ClickCounter::default(),
        dismiss: ClickCounter::default(),
    });
    cx.run_until_parked();

    // Tab order follows paint order: Pull, dismiss, Undo.
    for _ in 0..3 {
        tab(cx);
        press(cx, "enter");
    }

    let counts = host.read_with(cx, |host, _| {
        (host.pull.count(), host.dismiss.count(), host.undo.count())
    });
    assert_eq!(counts, (1, 1, 1));
}

/// A banner offering an operation's next step and two alternatives, recording presses.
struct OperationBannerHost {
    pressed: Rc<RefCell<Vec<&'static str>>>,
}

impl OperationBannerHost {
    fn record(&self, name: &'static str) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        let pressed = self.pressed.clone();
        move |_, _, _| pressed.borrow_mut().push(name)
    }
}

impl Render for OperationBannerHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        // Added out of order on purpose: the primary button is drawn first regardless.
        div().w(px(900.)).child(
            Banner::new("rebase", Tone::Info, "Rebasing topic: ready to continue")
                .action("Skip commit", self.record("skip"))
                .primary_action("Continue rebase", self.record("continue"))
                .action("Abort rebase", self.record("abort"))
                .on_dismiss(self.record("dismiss")),
        )
    }
}

/// After the first click the banner may offer the next step's buttons in the same place.
#[gpui::test]
fn a_double_click_on_a_banners_button_counts_once(cx: &mut TestAppContext) {
    init(cx);
    let pressed = Rc::new(RefCell::new(Vec::new()));
    let (_host, cx) = cx.add_window_view(|_, _| OperationBannerHost {
        pressed: pressed.clone(),
    });
    cx.run_until_parked();
    for label in ["Continue rebase", "Skip commit"] {
        let selector: &'static str = Box::leak(format!("banner-action:{label}").into_boxed_str());
        let position = cx.debug_bounds(selector).unwrap().center();
        for click_count in [1, 2] {
            cx.simulate_event(MouseDownEvent {
                position,
                click_count,
                ..Default::default()
            });
            cx.simulate_event(MouseUpEvent {
                position,
                click_count,
                ..Default::default()
            });
        }
    }
    assert_eq!(*pressed.borrow(), ["continue", "skip"]);
}

#[gpui::test]
fn a_banner_draws_its_primary_button_first_then_each_secondary_one(cx: &mut TestAppContext) {
    init(cx);
    let pressed = Rc::new(RefCell::new(Vec::new()));
    let (_host, cx) = cx.add_window_view(|_, _| OperationBannerHost {
        pressed: pressed.clone(),
    });
    cx.run_until_parked();

    // Tab order follows paint order, left to right.
    for _ in 0..4 {
        tab(cx);
        press(cx, "enter");
    }

    assert_eq!(*pressed.borrow(), ["continue", "skip", "abort", "dismiss"]);
}

/// A dialog whose body (twelve 48 px blocks) is taller than a 500 px window.
struct TallDialogHost;

impl Render for TallDialogHost {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        let blocks = (0..12).map(|index| {
            div()
                .debug_selector(move || format!("block-{index}"))
                .flex_none()
                .h(px(48.))
                .into_any_element()
        });
        div().size_full().child(
            Dialog::new("tall", "Create pull request")
                .children(blocks)
                .footer(Button::new("tall-create", "Create")),
        )
    }
}

/// On a window shorter than the dialog, the footer stays in the window, the body scrolls
/// between the title and the footer (with a scrollbar), and a wheel over it brings the
/// blocks below into view.
#[gpui::test]
fn a_dialog_taller_than_the_window_keeps_its_footer_in_view_and_scrolls_its_body(
    cx: &mut TestAppContext,
) {
    init(cx);
    let (_, cx) = cx.add_window_view(|_, _| TallDialogHost);
    cx.simulate_resize(gpui::size(px(800.), px(500.)));
    cx.run_until_parked();
    let bounds = |selector: &'static str, cx: &mut VisualTestContext| {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        cx.debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is drawn"))
    };
    let window = px(500.);
    let create = bounds("tall-create", cx);
    assert!(
        create.bottom() <= window,
        "the footer is in the window: {create:?}"
    );
    assert!(
        cx.debug_bounds("tall-body-scrollbar").is_some(),
        "the body shows a scrollbar"
    );
    let first = bounds("block-0", cx);
    assert!(
        bounds("block-11", cx).top() > create.top(),
        "the last block starts below the footer, out of view"
    );
    cx.simulate_event(gpui::ScrollEvent {
        position: first.center(),
        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-200.))),
        ..Default::default()
    });
    let scrolled = bounds("block-0", cx);
    assert!(
        scrolled.top() < first.top(),
        "the wheel scrolls the body: {first:?} then {scrolled:?}"
    );
    assert_eq!(bounds("tall-create", cx), create, "the footer stays put");
}
