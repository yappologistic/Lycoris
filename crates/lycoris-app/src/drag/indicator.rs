//! What a list draws while rows are dragged over it, from the drop place alone (row index ×
//! row height): the line between rows and the hint beside it.
//!
//! Both are absolutely placed children of the list's (relatively placed) container, so a list
//! adds them over its rows without touching how the rows lay out. A refused place draws in
//! `danger` and its hint gives the reason; an allowed one draws in the accent.

use gpui::{
    AnyElement, App, InteractiveElement as _, IntoElement, ParentElement as _, Pixels,
    SharedString, Styled as _, div,
};
use lycoris_theme::{ActiveTheme as _, Elevation, metrics};
use lycoris_ui::StyledExt as _;

/// The drop line at `top` (from the container's top edge), across the container's width
/// less `inset` on each side.
pub(crate) fn drop_line(top: Pixels, inset: Pixels, refused: bool, cx: &App) -> AnyElement {
    let colors = cx.theme().colors;
    div()
        .id("drag-drop-line")
        .debug_selector(move || {
            if refused {
                "drag-drop-line refused".into()
            } else {
                "drag-drop-line".into()
            }
        })
        .absolute()
        .left(inset)
        .right(inset)
        .top(top - metrics::DRAG_DROP_LINE / 2.)
        .h(metrics::DRAG_DROP_LINE)
        .rounded(metrics::DRAG_DROP_LINE)
        .bg(if refused {
            colors.danger
        } else {
            colors.accent_solid
        })
        .into_any_element()
}

/// The hint for a drop at `top`: what it does ("Squash into “…”") or why it can't
/// happen, right-aligned at the line or row it belongs to.
pub(crate) fn drop_hint(
    top: Pixels,
    inset: Pixels,
    text: SharedString,
    refused: bool,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let colors = theme.colors;
    let selector = text.clone();
    div()
        .id("drag-drop-hint")
        .debug_selector(move || format!("drag-drop-hint {selector}"))
        .absolute()
        .right(inset)
        .top(top)
        .max_w(metrics::DRAG_GHOST_MAX_WIDTH)
        .px_2()
        .py_0p5()
        .rounded(metrics::RADIUS_SM)
        .bg(colors.bg_raised)
        .shadow(Elevation::Level1.shadow(theme.appearance))
        .type_style(theme.typography.xs())
        .text_color(if refused {
            colors.danger
        } else {
            colors.text_secondary
        })
        .whitespace_nowrap()
        .overflow_hidden()
        .text_ellipsis()
        .child(text)
        .into_any_element()
}
