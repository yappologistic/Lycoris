//! The shell's geometry matches the design system's fixed sizes.

use gpui::{
    AppContext as _, Bounds, Context, InteractiveElement as _, IntoElement, Pixels, Render,
    Styled as _, TestAppContext, VisualTestContext, Window, div, px,
};
use lycoris_app::{ForceClientDecorations, Shell, TitlebarSlot};

fn open_shell(cx: &mut TestAppContext) -> &mut VisualTestContext {
    cx.update(|cx| crate::support::init_app(None, cx));
    let (_shell, cx) = cx.add_window_view(Shell::new);
    cx
}

fn bounds(cx: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
    let bounds = cx.debug_bounds(selector).unwrap_or_default();
    assert!(bounds.size.width > px(0.), "{selector} was not rendered");
    bounds
}

#[gpui::test]
fn regions_have_the_design_sizes(cx: &mut TestAppContext) {
    let cx = open_shell(cx);
    let titlebar = bounds(cx, "titlebar");
    let sidebar = bounds(cx, "sidebar");
    let sheet = bounds(cx, "sheet");
    let status = bounds(cx, "status-bar");
    let window = cx.update(|window, _| window.viewport_size());

    assert_eq!(titlebar.size.height, px(40.));
    assert_eq!(titlebar.size.width, window.width);
    assert_eq!(sidebar.size.width, px(224.));
    assert_eq!(status.size.height, px(28.));
    assert_eq!(status.origin.y + status.size.height, window.height);

    // The sheet sits right of the sidebar, between the title bar and the status bar, 8 px
    // from the window's right edge.
    assert_eq!(sheet.origin.x, px(224.));
    assert_eq!(sheet.origin.y, px(40.));
    assert_eq!(sheet.origin.y + sheet.size.height, status.origin.y);
    assert_eq!(sheet.origin.x + sheet.size.width, window.width - px(8.));
}

#[gpui::test]
fn palette_trigger_is_centred_on_the_window(cx: &mut TestAppContext) {
    let cx = open_shell(cx);
    let trigger = bounds(cx, "palette-trigger");
    let window = cx.update(|window, _| window.viewport_size());

    assert_eq!(trigger.size.width, px(340.));
    assert_eq!(trigger.size.height, px(28.));
    let centre = trigger.origin.x + trigger.size.width / 2.;
    assert!(
        (centre - window.width / 2.).abs() < px(1.),
        "trigger centre {centre:?}"
    );
}

#[gpui::test]
fn first_title_bar_slot_starts_at_the_bar_padding(cx: &mut TestAppContext) {
    // With client-side decorations and the default layout (all controls on the right), the
    // empty left control group must not add a gap before the first slot.
    cx.update(|cx| cx.set_global(ForceClientDecorations(true)));
    cx.update(|cx| crate::support::init_app(None, cx));
    let (shell, cx) = cx.add_window_view(Shell::new);
    shell.update(cx, |shell, cx| {
        let switcher = cx.new(|_| SlotProbe);
        shell.set_titlebar_slot(TitlebarSlot::RepositorySwitcher, Some(switcher.into()), cx);
    });
    let slot = bounds(cx, "slot-probe");

    assert_eq!(slot.origin.x, px(8.));
}

#[gpui::test]
fn an_empty_title_bar_has_no_actions(cx: &mut TestAppContext) {
    // The shell draws no actions of its own: besides the palette trigger and the window
    // controls, the title bar holds only what features put in its slots. With no repository
    // listed, that is the repository slot's "Add repository".
    cx.update(|cx| cx.set_global(ForceClientDecorations(true)));
    let cx = open_shell(cx);
    assert!(cx.debug_bounds("slot-probe").is_none());
    assert!(cx.debug_bounds("add-repository").is_some());
}

/// A stand-in for a feature view in a title-bar slot.
struct SlotProbe;

impl Render for SlotProbe {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .debug_selector(|| "slot-probe".into())
            .w(px(120.))
            .h(px(28.))
    }
}

/// A title-bar slot as wide as `width`.
struct WideSlot {
    width: Pixels,
}

impl Render for WideSlot {
    fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
        div()
            .debug_selector(|| "wide-slot".into())
            .w(self.width)
            .h(px(28.))
    }
}

#[gpui::test]
fn slots_that_reach_the_centre_push_the_palette_trigger_aside(cx: &mut TestAppContext) {
    cx.update(|cx| crate::support::init_app(None, cx));
    let (shell, cx) = cx.add_window_view(Shell::new);
    let window = cx.update(|window, _| window.viewport_size());
    // Wider than the space left of a centred trigger.
    let width = window.width / 2.;
    shell.update(cx, |shell, cx| {
        let slot = cx.new(|_| WideSlot { width });
        shell.set_titlebar_slot(TitlebarSlot::RepositorySwitcher, Some(slot.into()), cx);
    });
    let slot = bounds(cx, "wide-slot");
    let trigger = bounds(cx, "palette-trigger");
    assert!(
        trigger.left() >= slot.right() + px(16.),
        "the trigger keeps a 16 px gap after the slots: slot ends {:?}, trigger starts {:?}",
        slot.right(),
        trigger.left()
    );
    assert!(trigger.right() <= window.width, "and stays in the window");
}

/// Each window button names itself on hover, like every other icon button.
#[gpui::test]
fn the_window_buttons_name_themselves_on_hover(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_global(ForceClientDecorations(true)));
    let cx = open_shell(cx);
    for (button, name) in [
        ("minimize", "tooltip Minimize"),
        ("maximize", "tooltip Maximize"),
        ("close", "tooltip Close"),
    ] {
        let at = bounds(cx, button).center();
        assert!(cx.debug_bounds(name).is_none());
        cx.simulate_mouse_move(at, None, gpui::Modifiers::none());
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert!(
            cx.debug_bounds(name).is_some(),
            "{button}: {name} after the hover delay"
        );
    }
}
