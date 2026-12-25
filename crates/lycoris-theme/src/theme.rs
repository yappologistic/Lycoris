//! The resolved theme and the user's preference.

use gpui::{App, Global, Pixels, WindowAppearance};

use crate::{AccentColor, Colors, Density, ThemeId, ThemeSelection, Typography};

/// Light or dark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Appearance {
    /// Light surfaces, dark text.
    Light,
    /// Dark surfaces, light text.
    Dark,
}

impl From<WindowAppearance> for Appearance {
    fn from(appearance: WindowAppearance) -> Self {
        match appearance {
            WindowAppearance::Light | WindowAppearance::VibrantLight => Self::Light,
            WindowAppearance::Dark | WindowAppearance::VibrantDark => Self::Dark,
        }
    }
}

/// The theme the user picked in Settings. `System` follows the desktop's colour-scheme
/// preference (the xdg-desktop-portal setting on Linux).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThemePreference {
    /// Follow the desktop.
    #[default]
    System,
    /// Always light.
    Light,
    /// Always dark.
    Dark,
}

impl Global for ThemePreference {}

/// Whether diffs and states use the colour-blind friendly blue/orange palette, the
/// "Colour-blind friendly diffs" setting. Installed as a global next to [`ThemePreference`];
/// [`Theme::sync`] applies it, so it survives desktop light/dark switches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ColorblindDiffs(pub bool);

impl Global for ColorblindDiffs {}

impl ThemePreference {
    /// The appearance this preference resolves to while the desktop reports `system`.
    pub fn resolve(self, system: WindowAppearance) -> Appearance {
        match self {
            Self::System => system.into(),
            Self::Light => Appearance::Light,
            Self::Dark => Appearance::Dark,
        }
    }
}

/// The theme every view renders with: one theme's colours plus the user's typography.
/// Installed as a GPUI global; read it with [`ActiveTheme::theme`].
#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    /// Which colour theme `colors` comes from.
    pub id: ThemeId,
    /// Whether `colors` is a light or a dark palette (`id`'s appearance).
    pub appearance: Appearance,
    /// The colour tokens.
    pub colors: Colors,
    /// Fonts, the type scale and the row density ([`Self::density`]).
    pub typography: Typography,
}

impl Global for Theme {}

impl Theme {
    /// Lycoris's own theme for `appearance` with default typography.
    pub fn new(appearance: Appearance) -> Self {
        Self::of(ThemeId::lycoris(appearance))
    }

    /// The colour theme `id` with default typography.
    pub fn of(id: ThemeId) -> Self {
        Self {
            id,
            appearance: id.appearance(),
            colors: *id.colors(),
            typography: Typography::default(),
        }
    }

    /// Resolves the installed [`ThemePreference`] (default: follow the desktop) against the
    /// desktop's current `appearance`, takes that appearance's theme from the installed
    /// [`ThemeSelection`] (default: Lycoris's), and installs the result, keeping the current
    /// typography and applying the installed [`AccentColor`] and [`ColorblindDiffs`] when it
    /// is on. Call it at startup and from `observe_window_appearance`.
    ///
    /// The colours are a copy of the theme's resolved table (`ThemeId::colors`), so a switch
    /// costs one copy and the global is replaced only when something changed: one redraw.
    pub fn sync(appearance: WindowAppearance, cx: &mut App) {
        let preference = cx
            .try_global::<ThemePreference>()
            .copied()
            .unwrap_or_default();
        let resolved = preference.resolve(appearance);
        let id = cx
            .try_global::<ThemeSelection>()
            .copied()
            .unwrap_or_default()
            .for_appearance(resolved);
        let typography = cx
            .try_global::<Self>()
            .map(|theme| theme.typography.clone());
        let colorblind = cx
            .try_global::<ColorblindDiffs>()
            .is_some_and(|colorblind| colorblind.0);
        let mut colors = if colorblind {
            *id.colorblind_colors()
        } else {
            *id.colors()
        };
        if let Some(&accent) = cx.try_global::<AccentColor>() {
            colors = colors.with_accent(accent);
        }
        let theme = Self {
            id,
            appearance: id.appearance(),
            colors,
            typography: typography.unwrap_or_default(),
        };
        if cx.try_global::<Self>() != Some(&theme) {
            cx.set_global(theme);
        }
    }

    /// The row density in force (Settings → Appearance → Density). It is kept in the
    /// typography, whose diff line height follows it, so it survives [`Self::sync`] with the
    /// fonts. Views size rows with the accessors below, read while rendering, so a change
    /// redraws them in one frame; the `metrics` constants of the same sizes are only the
    /// values at [`Density::Default`].
    pub fn density(&self) -> Density {
        self.typography.density
    }

    /// Height of a one-line list row (files, navigation, branches, menus): 24, 28 or 32.
    pub fn list_row_height(&self) -> Pixels {
        self.density().list_row_height()
    }

    /// Height of a commit row in History: 28, 32 or 36.
    pub fn commit_row_height(&self) -> Pixels {
        self.density().commit_row_height()
    }

    /// Height of a two-line list row (stashes, pull requests, issues, notifications): 48,
    /// 56 or 64.
    pub fn two_line_row_height(&self) -> Pixels {
        self.density().two_line_row_height()
    }

    /// Height of a panel header: 40, 44 or 48.
    pub fn panel_header_height(&self) -> Pixels {
        self.density().panel_header_height()
    }

    /// Distance from a list's edge to its rows' text: 12 when compact, else 16.
    pub fn row_text_inset(&self) -> Pixels {
        self.density().row_text_inset()
    }

    /// Horizontal padding inside a list row's fill, which with the list's own 8 px makes
    /// [`Self::row_text_inset`]: 4 when compact, else 8.
    pub fn row_padding(&self) -> Pixels {
        self.density().row_padding()
    }
}

/// Access to the installed [`Theme`].
pub trait ActiveTheme {
    /// The installed theme. Falls back to the dark theme's tokens if none is installed yet,
    /// so a missing [`Theme::sync`] call shows wrong colours instead of crashing.
    fn theme(&self) -> &Theme;
}

impl ActiveTheme for App {
    fn theme(&self) -> &Theme {
        static FALLBACK: std::sync::LazyLock<Theme> =
            std::sync::LazyLock::new(|| Theme::new(Appearance::Dark));
        self.try_global::<Theme>().unwrap_or(&FALLBACK)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preference_resolution() {
        assert_eq!(
            ThemePreference::System.resolve(WindowAppearance::Dark),
            Appearance::Dark
        );
        assert_eq!(
            ThemePreference::System.resolve(WindowAppearance::VibrantLight),
            Appearance::Light
        );
        assert_eq!(
            ThemePreference::Light.resolve(WindowAppearance::Dark),
            Appearance::Light
        );
        assert_eq!(
            ThemePreference::Dark.resolve(WindowAppearance::Light),
            Appearance::Dark
        );
    }
}
