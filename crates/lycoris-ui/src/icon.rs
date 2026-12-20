//! A single icon.

use gpui::{App, Hsla, IntoElement, Pixels, RenderOnce, Styled, Window, svg};
use lycoris_assets::IconName;
use lycoris_theme::{ActiveTheme, metrics};

/// One bundled icon. Defaults to 16 px in `icon.default`.
#[derive(Clone, Copy, Debug, IntoElement)]
pub struct Icon {
    name: IconName,
    size: Pixels,
    color: Option<Hsla>,
}

impl Icon {
    /// A 16 px icon.
    pub fn new(name: IconName) -> Self {
        Self {
            name,
            size: metrics::ICON_MD,
            color: None,
        }
    }

    /// Sets the size; use one of the `metrics::ICON_*` sizes.
    #[must_use]
    pub fn size(mut self, size: Pixels) -> Self {
        self.size = size;
        self
    }

    /// Tints the icon with `color` instead of `icon.default`.
    #[must_use]
    pub fn color(mut self, color: Hsla) -> Self {
        self.color = Some(color);
        self
    }
}

impl RenderOnce for Icon {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let color = self.color.unwrap_or(cx.theme().colors.icon_default);
        svg()
            .path(self.name.path())
            .size(self.size)
            .flex_none()
            .text_color(color)
    }
}
