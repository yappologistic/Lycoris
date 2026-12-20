//! [`BotChip`]: the small "bot" word beside an account's name when the account is a bot (an
//! app acting as itself, such as a review bot), so it is never mistaken for a person.

use gpui::{App, IntoElement, ParentElement as _, RenderOnce, Styled as _, Window, div};
use lycoris_theme::{ActiveTheme as _, metrics};

use crate::StyledExt as _;

/// The word the chip shows, as GitHub labels bot accounts.
pub const BOT_WORD: &str = "bot";

/// "bot" in a neutral filled chip, as tall as a ref chip, set beside a bot account's name in
/// headers, sidebars and the conversation. It never takes the name's place, and it never
/// shrinks: the name truncates first.
#[derive(Clone, Copy, Debug, Default, IntoElement)]
pub struct BotChip;

impl BotChip {
    /// The chip.
    pub fn new() -> Self {
        Self
    }
}

impl RenderOnce for BotChip {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        div()
            .flex()
            .flex_none()
            .items_center()
            .h(metrics::REF_CHIP_HEIGHT)
            .px_1p5()
            .rounded(metrics::RADIUS_SM)
            .bg(colors.chip_fill)
            .type_style(theme.typography.xs())
            .text_color(colors.text_secondary)
            .whitespace_nowrap()
            .child(BOT_WORD)
    }
}
