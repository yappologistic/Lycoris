//! [`ConflictLegend`]: the line a conflicted file's diff carries in its header, saying what
//! the two sides of the diff are.

use gpui::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    Styled as _, Window, div,
};
use lycoris_git::ConflictSides;
use lycoris_theme::ActiveTheme as _;
use lycoris_ui::StyledExt as _;

use super::describe::legend;

/// "Against main · feature's lines added between markers": put into the diff pane's toolbar
/// while it shows a conflicted file (`DiffSource::Conflict`), named after the sides the
/// conflict panel uses, so during a rebase the names follow what the user sees.
#[derive(Debug, Default)]
pub struct ConflictLegend {
    text: SharedString,
}

impl ConflictLegend {
    /// Names the sides; without names (not read yet, or an operation git keeps no record
    /// of) the words stay neutral.
    pub fn set_sides(&mut self, sides: Option<&ConflictSides>, cx: &mut Context<'_, Self>) {
        let text = SharedString::from(legend(sides));
        if self.text != text {
            self.text = text;
            cx.notify();
        }
    }

    /// The text shown.
    pub fn text(&self) -> &SharedString {
        &self.text
    }
}

impl Render for ConflictLegend {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .debug_selector(|| "conflict-legend".into())
            .min_w_0()
            .truncate()
            .type_style(theme.typography.sm())
            .text_color(theme.colors.text_secondary)
            .child(self.text.clone())
    }
}
