//! The label that follows the pointer while rows are dragged: what is moving, on a raised
//! surface, drawn by GPUI at the pointer from the frame the drag starts.

use gpui::{
    Context, IntoElement, ParentElement as _, Render, SharedString, Styled as _, Window, div,
};
use lycoris_theme::{ActiveTheme as _, Elevation, metrics};
use lycoris_ui::StyledExt as _;

/// The drag ghost: one line of text, cut with an ellipsis past
/// [`metrics::DRAG_GHOST_MAX_WIDTH`].
#[derive(Debug)]
pub(crate) struct DragGhost {
    label: SharedString,
}

impl DragGhost {
    /// A ghost saying `label`.
    pub(crate) fn new(label: SharedString) -> Self {
        Self { label }
    }
}

impl Render for DragGhost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        div()
            .max_w(metrics::DRAG_GHOST_MAX_WIDTH)
            .px_2()
            .py_1()
            .rounded(metrics::RADIUS_MD)
            .bg(colors.bg_raised)
            .border_1()
            .border_color(colors.border_subtle)
            .shadow(Elevation::Level2.shadow(theme.appearance))
            .type_style(theme.typography.sm())
            .text_color(colors.text_primary)
            .whitespace_nowrap()
            .overflow_hidden()
            .text_ellipsis()
            .child(self.label.clone())
    }
}
