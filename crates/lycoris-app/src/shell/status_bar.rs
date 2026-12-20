//! The status bar: the sidebar toggle, the current screen's summary and the feature slots on
//! the left, the current screen's key hints and the command palette hint on the right.

use std::collections::BTreeMap;

use gpui::{
    Action, AnyElement, AnyView, App, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, Styled as _, Window, div,
};
use lycoris_assets::IconName;
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{IconButton, IconButtonSize, KeyHint, StyledExt as _};

use super::{ScreenStatus, StatusSlot, ToggleSidebar};
use crate::{keymap, palette};

/// The bar for the current screen's `status` (none before the first screen is built) and the
/// feature `slots`.
pub(super) fn render(
    status: Option<&ScreenStatus>,
    slots: &BTreeMap<StatusSlot, AnyView>,
    window: &Window,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let summary = status.and_then(|status| status.summary.clone());
    let hints = status
        .map_or(&[][..], |status| &status.hints[..])
        .iter()
        .filter_map(|hint| key_hint(hint.action.as_ref(), hint.label.clone(), window, cx))
        .chain(key_hint(&palette::Toggle, "Commands".into(), window, cx));
    div()
        .debug_selector(|| "status-bar".into())
        .flex()
        .flex_none()
        .items_center()
        .gap_4()
        .h(metrics::STATUS_BAR_HEIGHT)
        .px_3()
        .type_style(theme.typography.sm())
        .text_color(theme.colors.text_secondary)
        .child(sidebar_toggle(window, cx))
        .children(summary)
        .children(slots.values().cloned())
        .child(div().flex_1())
        .children(hints)
        .into_any_element()
}

/// The icon button that switches the sidebar between the full sidebar and the rail, the same
/// [`ToggleSidebar`] its shortcut runs.
fn sidebar_toggle(window: &Window, cx: &App) -> impl IntoElement + use<> {
    let shortcut = keymap::shown_binding(&ToggleSidebar, None, window, cx)
        .map(|binding| SharedString::from(keymap::keycap_labels(&binding).join("+")));
    div().debug_selector(|| "sidebar-toggle".into()).child(
        IconButton::new("sidebar-toggle", IconName::PanelLeft)
            .size(IconButtonSize::Sm)
            .tooltip("Toggle sidebar", shortcut)
            .on_click(|_, window, cx| window.dispatch_action(Box::new(ToggleSidebar), cx)),
    )
}

/// The hint for `action`'s binding, findable as `status-hint-<label>`, or `None` when the
/// action has no binding in the active keymap (the user may have unbound it).
fn key_hint(
    action: &dyn Action,
    label: SharedString,
    window: &Window,
    cx: &App,
) -> Option<AnyElement> {
    let binding = keymap::shown_binding(action, None, window, cx)?;
    let selector = format!("status-hint-{label}");
    Some(
        div()
            .debug_selector(move || selector)
            .child(KeyHint::with_keycaps(keymap::keycaps(&binding), label))
            .into_any_element(),
    )
}
