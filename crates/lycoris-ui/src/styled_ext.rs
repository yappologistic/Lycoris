//! Type-scale helpers for any styled element.

use gpui::Styled;
use lycoris_theme::TypeStyle;

/// Extra styling helpers on every GPUI element.
pub trait StyledExt: Styled + Sized {
    /// Applies a type-scale entry: size, line height and weight.
    #[must_use]
    fn type_style(self, style: TypeStyle) -> Self {
        self.text_size(style.size)
            .line_height(style.line_height)
            .font_weight(style.weight)
    }
}

impl<E: Styled> StyledExt for E {}
