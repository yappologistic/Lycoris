//! Shadows of floating surfaces.

use gpui::{BoxShadow, Hsla, black, point, px};

use crate::Appearance;

/// How far a floating surface rises above the sheet. Docked surfaces (desk, sheet, panels,
/// rows, buttons, fields) have no elevation and no shadow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Elevation {
    /// Tooltips and toasts.
    Level1,
    /// Menus, context menus, popovers, selects, the palette and dialogs.
    Level2,
}

impl Elevation {
    /// The two-layer shadow for this level in `appearance`: a tight contact shadow plus a
    /// soft ambient one. Pair it with `bg.raised`, whose fill sets the surface off the sheet
    /// with no outline.
    ///
    /// The table holds the design's CSS values (y offset, blur, opacity); `css_shadow`
    /// converts the blur to GPUI's units.
    pub fn shadow(self, appearance: Appearance) -> Vec<BoxShadow> {
        let (contact, ambient) = match (self, appearance) {
            (Self::Level1, Appearance::Dark) => ((1., 2., 0.50), (4., 12., 0.35)),
            (Self::Level1, Appearance::Light) => ((1., 2., 0.06), (4., 12., 0.08)),
            (Self::Level2, Appearance::Dark) => ((2., 4., 0.40), (12., 32., 0.50)),
            (Self::Level2, Appearance::Light) => ((2., 4., 0.06), (12., 32., 0.14)),
        };
        [contact, ambient]
            .into_iter()
            .map(|(y, blur, opacity)| css_shadow(y, blur, opacity))
            .collect()
    }
}

/// A shadow written as CSS `0 <y>px <blur>px rgba(0,0,0,<opacity>)`, in GPUI's units.
///
/// CSS defines the blur radius as twice the Gaussian's standard deviation, while GPUI's
/// shader takes `blur_radius` as the standard deviation itself (`prepare_blurred_rounded_rect`
/// in `gpui_wgpu`'s `shaders.wgsl` names the parameter `sigma`). Passing the CSS value through
/// unchanged draws every shadow twice as wide as designed.
fn css_shadow(y: f32, blur: f32, opacity: f32) -> BoxShadow {
    BoxShadow {
        color: shadow_color(opacity),
        offset: point(px(0.), px(y)),
        blur_radius: px(blur / 2.),
        spread_radius: px(0.),
        inset: false,
    }
}

/// The sheet's separation from the desk besides its fill: on light, where a white
/// sheet on a pale desk under a blurred, translucent window can wash out, a contact shadow
/// one step softer than a segment's; none on dark, where the fill step does it.
pub fn sheet_shadow(appearance: Appearance) -> Vec<BoxShadow> {
    match appearance {
        Appearance::Dark => Vec::new(),
        Appearance::Light => vec![css_shadow(1., 3., 0.05)],
    }
}

/// The faint lift of the selected segment in a segmented control: none on dark, where
/// the raised fill and ring already separate it, and a 1 px contact shadow on light.
pub fn selected_segment_shadow(appearance: Appearance) -> Vec<BoxShadow> {
    match appearance {
        Appearance::Dark => Vec::new(),
        Appearance::Light => vec![css_shadow(1., 2., 0.06)],
    }
}

fn shadow_color(opacity: f32) -> Hsla {
    black().opacity(opacity)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_two_casts_a_wider_shadow_than_level_one() {
        for appearance in [Appearance::Dark, Appearance::Light] {
            let one = Elevation::Level1.shadow(appearance);
            let two = Elevation::Level2.shadow(appearance);
            assert_eq!((one.len(), two.len()), (2, 2));
            assert!(two[1].blur_radius > one[1].blur_radius);
        }
        // The design's CSS blur of 32 px is a Gaussian with a standard deviation of 16 px.
        assert_eq!(
            Elevation::Level2.shadow(Appearance::Dark)[1].blur_radius,
            px(16.)
        );
        // Light shadows are much fainter than dark ones.
        assert!(
            Elevation::Level2.shadow(Appearance::Light)[1].color.a
                < Elevation::Level2.shadow(Appearance::Dark)[1].color.a
        );
    }
}
