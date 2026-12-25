//! The title bar: drag area, the feature slots, the command palette trigger and the window
//! controls in the desktop's button layout.

use std::collections::BTreeMap;

use gpui::{
    AnyElement, AnyView, Context, Decorations, Entity, InteractiveElement as _, IntoElement,
    KeyContext, MouseButton, ParentElement as _, Styled as _, Window, WindowButton,
    WindowButtonLayout, WindowControls, div, prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{Icon, IconButton, Menu, PopoverAnchor, StyledExt as _};

use super::{Shell, TitlebarSlot, window_frame};
use crate::{keymap, palette};

pub(super) fn render(
    slots: &BTreeMap<TitlebarSlot, AnyView>,
    app_menu: Option<Entity<Menu>>,
    window: &mut Window,
    cx: &mut Context<'_, Shell>,
) -> AnyElement {
    let client_side = matches!(
        window_frame::decorations(window, cx),
        Decorations::Client { .. }
    );
    let layout = cx
        .button_layout()
        .unwrap_or_else(WindowButtonLayout::linux_default);
    let controls = window.window_controls();
    let maximized = window.is_maximized();

    div()
        .id("titlebar")
        .debug_selector(|| "titlebar".into())
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .h(metrics::TITLEBAR_HEIGHT)
        // Empty title-bar areas move the window; a double click maximizes.
        .on_mouse_down(MouseButton::Left, |event, window, _| {
            if event.click_count == 2 {
                window.zoom_window();
            } else {
                window.start_window_move();
            }
        })
        .on_mouse_down(MouseButton::Right, |event, window, _| {
            window.show_window_menu(event.position);
        })
        // Three columns: the two sides grow from nothing by equal shares, so the trigger
        // sits at the window's centre while the slots leave room for it. Neither side shrinks
        // below its content, so when the slots grow (a pull request and its checks, a narrow
        // window) the trigger moves right, then narrows, instead of covering them. The bar's
        // paddings sit inside the sides, where they cannot pull the trigger off centre.
        .child(
            div().flex().flex_1().child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .pl_2()
                    .pr_4()
                    .when(client_side, |side| {
                        side.children(window_buttons(&layout.left, controls, maximized))
                    })
                    .children(slots.values().map(|view| no_drag().child(view.clone()))),
            ),
        )
        // The application menu (F10) hangs under the trigger: it adds no control.
        .child(
            PopoverAnchor::new(palette_trigger(window, cx)).popover(
                app_menu.map(|menu| div().debug_selector(|| "app-menu".into()).child(menu)),
            ),
        )
        .child(
            div().flex().flex_1().justify_end().child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .pl_4()
                    .pr(metrics::TITLEBAR_TRAILING_PADDING)
                    .when(client_side, |side| {
                        side.children(window_buttons(&layout.right, controls, maximized))
                    }),
            ),
        )
        .into_any_element()
}

/// The field-styled trigger that opens the command palette. Its keycaps show the palette's
/// binding in the active keymap, looked up in the shell's `Workspace` context where the
/// binding lives rather than around the focused element: chrome stays the same wherever
/// focus is, instead of losing its keys while a field that shadows them is focused.
fn palette_trigger(window: &Window, cx: &mut Context<'_, Shell>) -> impl IntoElement {
    let mut workspace = KeyContext::default();
    workspace.add(super::WORKSPACE_CONTEXT);
    let keys = window
        .bindings_for_action_in_context(&palette::Toggle, workspace)
        .into_iter()
        .next()
        .map(|binding| keymap::keycaps(&binding));
    // Toggles on press, like a menu trigger. The open palette closes itself on any press
    // outside it, but only once this event has been handled; toggling here (while it is still
    // open) closes it, where a click handler would run after it closed and open it again.
    let on_press = cx.listener(|shell, _: &gpui::MouseDownEvent, window, cx| {
        cx.stop_propagation();
        shell.toggle_palette(window, cx);
    });
    let theme = cx.theme();
    let colors = theme.colors;
    div()
        .id("palette-trigger")
        .debug_selector(|| "palette-trigger".into())
        .flex()
        .items_center()
        .gap_1p5()
        .w(metrics::PALETTE_TRIGGER_WIDTH)
        .min_w_0()
        .flex_shrink(1.)
        .h(metrics::CONTROL_HEIGHT)
        .px_2()
        .rounded(metrics::RADIUS_MD)
        // A filled box on the desk, brighter on hover: no outline.
        .bg(colors.bg_field_app)
        .type_style(theme.typography.md())
        .text_color(colors.text_tertiary)
        .child(Icon::new(IconName::Search).size(metrics::ICON_SM))
        .child(div().flex_1().min_w_0().truncate().child("Search or run a command"))
        .children(keys)
        .hover(move |style| style.bg(colors.field_hover_app))
        // The trigger sits on the drag area: its press must not start a window move.
        .on_mouse_down(MouseButton::Left, on_press)
}

/// The window controls on one side of the title bar, in the desktop's order, limited to the
/// ones the platform supports. `None` when that side has no buttons, so an empty group takes
/// no space in the bar's gap sequence.
fn window_buttons(
    side: &[Option<WindowButton>],
    controls: WindowControls,
    maximized: bool,
) -> Option<impl IntoElement> {
    let buttons = side.iter().flatten().filter_map(move |button| {
        let id = button.id();
        match button {
            WindowButton::Minimize => controls.minimize.then(|| {
                IconButton::new(id, IconName::Minus)
                    .tooltip("Minimize", None)
                    .on_click(|_, window, _| window.minimize_window())
            }),
            WindowButton::Maximize => controls.maximize.then(|| {
                let (icon, name) = if maximized {
                    (IconName::Copy, "Restore")
                } else {
                    (IconName::Square, "Maximize")
                };
                IconButton::new(id, icon)
                    .tooltip(name, None)
                    .icon_size(metrics::ICON_SM)
                    .on_click(|_, window, _| window.zoom_window())
            }),
            WindowButton::Close => Some(
                IconButton::new(id, IconName::X)
                    .tooltip("Close", None)
                    .on_click(|_, window, cx| {
                        if crate::background::may_close_window(cx) {
                            window.remove_window();
                        }
                    }),
            ),
        }
    });
    let buttons: Vec<IconButton> = buttons.collect();
    (!buttons.is_empty()).then(|| no_drag().gap_1().children(buttons))
}

/// A row whose clicks never start a window move.
fn no_drag() -> gpui::Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
}
