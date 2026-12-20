//! `Menu` inside a `PopoverAnchor`: keyboard navigation, type-ahead, mouse activation,
//! dismissal and focus return.

use std::{cell::RefCell, rc::Rc};

use gpui::{
    App, Context, DismissEvent, Entity, FocusHandle, Focusable as _, IntoElement, Modifiers,
    MouseButton, ParentElement as _, Render, Styled as _, Subscription, TestAppContext,
    VisualTestContext, Window, div, point, prelude::*, px,
};
use lycoris_ui::{Menu, MenuEntry, PopoverAnchor};

use crate::support::init;

type Log = Rc<RefCell<Vec<&'static str>>>;

/// A 28 px trigger 16 px from the top-left corner, with the menu attached below it.
struct Host {
    focus: FocusHandle,
    menu: Option<Entity<Menu>>,
    ran: Log,
    dismissals: usize,
    dismiss: Option<Subscription>,
}

impl Host {
    fn open(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let ran = self.ran.clone();
        let log = move |name: &'static str| {
            let ran = ran.clone();
            move |_: &mut Window, _: &mut App| ran.borrow_mut().push(name)
        };
        let menu = Menu::build(window, cx, |menu| {
            menu.entry(MenuEntry::new("Fetch", log("fetch")).shortcut("Ctrl+Shift+F"))
                .entry(MenuEntry::new("Pull", log("pull")).disabled(true))
                .entry(MenuEntry::new("Push", log("push")))
                .separator()
                .entry(MenuEntry::new("Rename…", log("rename")))
                .entry(MenuEntry::new("Revert…", log("revert")))
                .entry(MenuEntry::new("Delete branch…", log("delete")).destructive())
        });
        self.dismiss = Some(
            cx.subscribe_in(&menu, window, |host, _, _: &DismissEvent, _, cx| {
                host.menu = None;
                host.dismissals += 1;
                cx.notify();
            }),
        );
        self.menu = Some(menu);
        cx.notify();
    }
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .size_full()
            .p(px(16.))
            .track_focus(&self.focus)
            .child(PopoverAnchor::new(div().id("trigger").size(px(28.))).popover(self.menu.clone()))
    }
}

fn setup(cx: &mut TestAppContext) -> (Entity<Host>, &mut VisualTestContext) {
    init(cx);
    let (host, cx) = cx.add_window_view(|_, cx| Host {
        focus: cx.focus_handle(),
        menu: None,
        ran: Log::default(),
        dismissals: 0,
        dismiss: None,
    });
    host.update_in(cx, |host, window, cx| {
        window.focus(&host.focus, cx);
        host.open(window, cx);
    });
    cx.run_until_parked();
    (host, cx)
}

fn highlighted(host: &Entity<Host>, cx: &mut VisualTestContext) -> Option<String> {
    host.read_with(cx, |host, cx| {
        host.menu
            .as_ref()
            .and_then(|menu| menu.read(cx).highlighted_label())
            .map(|label| label.to_string())
    })
}

fn ran(host: &Entity<Host>, cx: &mut VisualTestContext) -> Vec<&'static str> {
    host.read_with(cx, |host, _| host.ran.borrow().clone())
}

#[gpui::test]
fn arrows_skip_disabled_items_and_wrap(cx: &mut TestAppContext) {
    let (host, cx) = setup(cx);

    cx.simulate_keystrokes("down");
    assert_eq!(highlighted(&host, cx).as_deref(), Some("Fetch"));
    cx.simulate_keystrokes("down");
    assert_eq!(
        highlighted(&host, cx).as_deref(),
        Some("Push"),
        "Pull is disabled"
    );
    cx.simulate_keystrokes("end");
    assert_eq!(highlighted(&host, cx).as_deref(), Some("Delete branch…"));
    cx.simulate_keystrokes("down");
    assert_eq!(
        highlighted(&host, cx).as_deref(),
        Some("Fetch"),
        "wraps to the top"
    );
    cx.simulate_keystrokes("up");
    assert_eq!(
        highlighted(&host, cx).as_deref(),
        Some("Delete branch…"),
        "wraps to the end"
    );
    cx.simulate_keystrokes("home");
    assert_eq!(highlighted(&host, cx).as_deref(), Some("Fetch"));
}

#[gpui::test]
fn enter_runs_the_highlighted_item_closes_and_returns_focus(cx: &mut TestAppContext) {
    let (host, cx) = setup(cx);

    cx.simulate_keystrokes("down down enter");

    assert_eq!(ran(&host, cx), ["push"]);
    let (open, dismissals, focus) = host.read_with(cx, |host, _| {
        (host.menu.is_some(), host.dismissals, host.focus.clone())
    });
    assert!(!open);
    assert_eq!(dismissals, 1);
    assert!(
        cx.update(|window, _| focus.is_focused(window)),
        "focus returns to the opener"
    );
}

#[gpui::test]
fn escape_closes_without_running_anything(cx: &mut TestAppContext) {
    let (host, cx) = setup(cx);

    cx.simulate_keystrokes("down escape");

    assert_eq!(ran(&host, cx), Vec::<&str>::new());
    assert!(host.read_with(cx, |host, _| host.menu.is_none()));
}

#[gpui::test]
fn typing_jumps_to_matching_items(cx: &mut TestAppContext) {
    let (host, cx) = setup(cx);

    cx.simulate_input("r");
    assert_eq!(highlighted(&host, cx).as_deref(), Some("Rename…"));
    // The same letter again moves to the next match.
    cx.simulate_input("r");
    assert_eq!(highlighted(&host, cx).as_deref(), Some("Revert…"));
    // Disabled items never match.
    cx.simulate_keystrokes("home");
    cx.simulate_input("p");
    assert_eq!(highlighted(&host, cx).as_deref(), Some("Push"));
}

/// The centre of item `row` (0-based, counting the separator's 9 px) in the menu attached
/// under the trigger: trigger bottom 44 + gap 4 + border 1 + padding 4, items 28 px.
fn item_point(row: usize, after_separator: bool) -> gpui::Point<gpui::Pixels> {
    let row = f32::from(u8::try_from(row).unwrap_or_default());
    let separator = if after_separator { 9. } else { 0. };
    point(
        px(60.),
        px(44. + 4. + 1. + 4. + 28. * row + 14. + separator),
    )
}

#[gpui::test]
fn releasing_the_mouse_on_an_item_runs_it(cx: &mut TestAppContext) {
    let (host, cx) = setup(cx);

    // The disabled item ignores the click and the menu stays open.
    cx.simulate_click(item_point(1, false), Modifiers::none());
    assert_eq!(ran(&host, cx), Vec::<&str>::new());
    assert!(host.read_with(cx, |host, _| host.menu.is_some()));

    cx.simulate_mouse_move(item_point(3, true), None, Modifiers::none());
    assert_eq!(
        highlighted(&host, cx).as_deref(),
        Some("Rename…"),
        "hover highlights"
    );
    cx.simulate_click(item_point(3, true), Modifiers::none());
    assert_eq!(ran(&host, cx), ["rename"]);
    assert!(host.read_with(cx, |host, _| host.menu.is_none()));
}

#[gpui::test]
fn a_click_outsidedismisses(cx: &mut TestAppContext) {
    let (host, cx) = setup(cx);

    cx.simulate_mouse_down(
        point(px(600.), px(500.)),
        MouseButton::Left,
        Modifiers::none(),
    );

    assert!(host.read_with(cx, |host, _| host.menu.is_none()));
    assert_eq!(ran(&host, cx), Vec::<&str>::new());
    let menu_focus = host.read_with(cx, |host, _| host.focus.clone());
    assert!(cx.update(|window, _| menu_focus.is_focused(window)));
}

#[gpui::test]
fn the_menu_takes_focus_when_it_opens(cx: &mut TestAppContext) {
    let (host, cx) = setup(cx);
    let focused = cx.update(|window, cx| {
        host.read(cx)
            .menu
            .as_ref()
            .is_some_and(|menu| menu.focus_handle(cx).is_focused(window))
    });
    assert!(focused);
}
