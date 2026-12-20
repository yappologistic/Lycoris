//! Accent colours: the hue of selections, focus rings, checkboxes, toggles and links.
//!
//! The design's tokens are azure. Any other accent recolours the six accent tokens
//! (`accent.subtle`, `accent.subtle.raised`, `text.selection`, `accent.solid`, `accent.text`
//! and `accent.focus`) from a seed colour. Each token takes the seed's hue, keeps its own
//! saturation scaled by how saturated the seed is next to azure, and takes the lightness that
//! gives it the azure token's relative luminance. Equal luminance means equal contrast with
//! every surface and every text colour. So the contrast table and the selection rules
//! hold for every accent, including any colour the desktop reports, and a grey seed gives
//! neutral tokens.
//!
//! Hunk headers and "ours" conflict blocks stay blue: they belong to diffs, not to the accent.
//!
//! A named theme ([`ThemeId`](crate::ThemeId)) brings its own accent tokens:
//! [`AccentColor::Designed`] keeps them, any other accent recolours them by the same rule,
//! so the luminance (and every contrast) is that theme's.

use gpui::{Global, Hsla, hsla};

use crate::colors::{hex, relative_luminance};
use crate::{Appearance, Colors};

/// The seed of the designed tokens: azure's `accent.solid` in the dark palette.
const AZURE: u32 = 0x0039_8ad6;

/// A curated accent colour: the choices Settings offers next to the desktop's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Accent {
    /// The designed blue.
    #[default]
    Azure,
    /// Blue-green.
    Teal,
    /// Deep blue towards violet.
    Indigo,
    /// Rose pink.
    Pink,
    /// Warm orange.
    Orange,
    /// Grey-blue, nearly neutral.
    Slate,
}

impl Accent {
    /// Every curated accent, in the order Settings shows them.
    pub const ALL: [Accent; 6] = [
        Accent::Azure,
        Accent::Teal,
        Accent::Indigo,
        Accent::Pink,
        Accent::Orange,
        Accent::Slate,
    ];

    /// The name Settings shows.
    pub fn name(self) -> &'static str {
        match self {
            Accent::Azure => "Azure",
            Accent::Teal => "Teal",
            Accent::Indigo => "Indigo",
            Accent::Pink => "Pink",
            Accent::Orange => "Orange",
            Accent::Slate => "Slate",
        }
    }

    /// The colour this accent's tokens derive from (its hue and saturation count, not its
    /// lightness).
    fn seed(self) -> u32 {
        match self {
            Accent::Azure => AZURE,
            Accent::Teal => 0x002a_9d8f,
            Accent::Indigo => 0x005b_6ee1,
            Accent::Pink => 0x00d6_568c,
            Accent::Orange => 0x00e0_7b39,
            Accent::Slate => 0x006b_7a8f,
        }
    }
}

/// The accent the theme applies: the designed azure tokens, or tokens derived from a seed
/// colour. Installed as a global next to [`ThemePreference`](crate::ThemePreference);
/// [`Theme::sync`](crate::Theme::sync) applies it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum AccentColor {
    /// The theme's own accent tokens, unchanged: azure for Lycoris, the theme's accent for a
    /// named theme.
    #[default]
    Designed,
    /// Tokens derived from this colour (see the module docs).
    Seed(Hsla),
}

impl Global for AccentColor {}

impl From<Accent> for AccentColor {
    fn from(accent: Accent) -> Self {
        match accent {
            Accent::Azure => AccentColor::Designed,
            other => AccentColor::Seed(hex(other.seed())),
        }
    }
}

impl AccentColor {
    /// The accent for an sRGB colour with channels in `0.0..=1.0`, as the desktop portal's
    /// `accent-color` reports it, or `None` for a channel out of that range (the portal's way
    /// of saying the desktop has no accent).
    pub fn from_srgb(red: f64, green: f64, blue: f64) -> Option<Self> {
        let channels = [red, green, blue];
        if !channels.iter().all(|channel| (0.0..=1.0).contains(channel)) {
            return None;
        }
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a colour channel in 0..=1 needs no more than f32's precision"
        )]
        let [r, g, b] = channels.map(|channel| channel as f32);
        Some(AccentColor::Seed(gpui::Rgba { r, g, b, a: 1. }.into()))
    }

    /// `accent.solid` in `appearance` with this accent: the swatch Settings shows.
    pub fn solid(self, appearance: Appearance) -> Hsla {
        self.solid_on(&Colors::for_appearance(appearance))
    }

    /// `accent.solid` of `colors` (any theme's) with this accent. [`AccentColor::Designed`]
    /// keeps the theme's own accent.
    pub fn solid_on(self, colors: &Colors) -> Hsla {
        colors.with_accent(self).accent_solid
    }
}

impl Colors {
    /// These colours with the accent tokens recoloured for `accent` (see the module docs).
    #[must_use]
    pub fn with_accent(self, accent: AccentColor) -> Self {
        let AccentColor::Seed(seed) = accent else {
            return self;
        };
        let recolor = |token| recolor(token, seed);
        Self {
            accent_subtle: recolor(self.accent_subtle),
            accent_subtle_raised: recolor(self.accent_subtle_raised),
            text_selection: recolor(self.text_selection),
            accent_solid: recolor(self.accent_solid),
            accent_text: recolor(self.accent_text),
            accent_focus: recolor(self.accent_focus),
            ..self
        }
    }
}

/// `token` in `seed`'s hue, with its saturation scaled by the seed's next to azure's and the
/// lightness that keeps its relative luminance.
fn recolor(token: Hsla, seed: Hsla) -> Hsla {
    let azure = hex(AZURE);
    let saturation = (token.s * seed.s / azure.s).clamp(0., 1.);
    let target = relative_luminance(token);
    // Luminance only grows with lightness at a fixed hue and saturation, so halving the
    // range 24 times finds the lightness to well below one step of 8-bit colour.
    let (mut low, mut high) = (0_f32, 1_f32);
    for _ in 0..24 {
        let middle = f32::midpoint(low, high);
        if relative_luminance(hsla(seed.h, saturation, middle, 1.)) < target {
            low = middle;
        } else {
            high = middle;
        }
    }
    hsla(seed.h, saturation, f32::midpoint(low, high), token.a)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(colors: &Colors) -> [Hsla; 6] {
        [
            colors.accent_subtle,
            colors.accent_subtle_raised,
            colors.text_selection,
            colors.accent_solid,
            colors.accent_text,
            colors.accent_focus,
        ]
    }

    #[test]
    fn azure_is_the_design_unchanged() {
        assert_eq!(AccentColor::from(Accent::Azure), AccentColor::Designed);
        for appearance in [Appearance::Dark, Appearance::Light] {
            let colors = Colors::for_appearance(appearance);
            assert_eq!(colors.with_accent(AccentColor::Designed), colors);
        }
    }

    /// Equal luminance is what keeps every contrast ratio of the design for every accent.
    #[test]
    fn every_accent_keeps_the_luminance_of_the_azure_tokens() {
        for appearance in [Appearance::Dark, Appearance::Light] {
            let designed = Colors::for_appearance(appearance);
            for accent in Accent::ALL {
                let seed = hex(accent.seed());
                let colors = designed.with_accent(accent.into());
                for (want, got) in tokens(&designed).into_iter().zip(tokens(&colors)) {
                    let (want_l, got_l) = (relative_luminance(want), relative_luminance(got));
                    assert!(
                        (want_l - got_l).abs() < 0.001,
                        "{accent:?} {appearance:?}: luminance {got_l} instead of {want_l}"
                    );
                    if accent != Accent::Azure {
                        assert!((got.h - seed.h).abs() < 1e-6, "{accent:?} takes its hue");
                    }
                }
                let ratio = |c: &Colors| crate::colors::contrast_ratio(c.accent_text, c.bg_panel);
                assert!((ratio(&colors) - ratio(&designed)).abs() < 0.02);
            }
        }
    }

    #[test]
    fn the_desktop_colour_is_read_as_srgb_and_out_of_range_means_none() {
        assert_eq!(AccentColor::from_srgb(1.2, 0.5, 0.5), None);
        assert_eq!(AccentColor::from_srgb(-1., -1., -1.), None);
        let Some(AccentColor::Seed(seed)) = AccentColor::from_srgb(0.0, 0.5, 0.5) else {
            panic!("a colour in range is an accent");
        };
        assert!((seed.h - 0.5).abs() < 1e-3, "cyan has hue 180°");
    }

    #[test]
    fn a_grey_desktop_accent_gives_neutral_tokens() {
        let grey = AccentColor::from_srgb(0.5, 0.5, 0.5).unwrap();
        let colors = Colors::dark().with_accent(grey);
        assert!(tokens(&colors).iter().all(|token| token.s == 0.));
    }

    #[test]
    fn the_swatch_is_the_solid_accent() {
        assert_eq!(
            AccentColor::Designed.solid(Appearance::Light),
            Colors::light().accent_solid
        );
        assert_ne!(
            AccentColor::from(Accent::Pink).solid(Appearance::Dark),
            Colors::dark().accent_solid
        );
    }
}
