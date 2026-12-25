//! The colour themes Settings offers: Lycoris's own light and dark palettes and popular
//! editor themes, picked separately for dark and light.
//!
//! # The registry
//!
//! [`ThemeId`] names every theme; [`ThemeId::DARK`] and [`ThemeId::LIGHT`] list them in the
//! order Settings shows them: Lycoris first, then the families that ship both styles in the
//! same position of both lists (so a pair sits in one column of the two pickers), then the
//! themes without a counterpart. [`ThemeId::key`] is the value `settings.toml`
//! stores (`appearance.dark_theme = "dracula"`) and [`ThemeId::from_key`] reads it back.
//! [`ThemeSelection`] is the user's dark and light pick; [`Theme::sync`](crate::Theme::sync)
//! installs the one the current appearance calls for, so following the desktop switches
//! between the two.
//!
//! # How a named theme is built
//!
//! Each theme is a [`Palette`](palette::Palette): the colours its upstream project defines
//! (editor and sidebar backgrounds, text tiers, accent, the named hues and the syntax
//! colours), copied from the official source named in its data file. One derivation
//! ([`derive`]) maps a palette to every [`Colors`] token with Lycoris's rules: controls are
//! told apart by fill steps solved for a contrast ratio, diff and state fills are the theme's
//! own hues laid over its editor background at fixed strengths, and the primary button is
//! the theme's text colour. A value that misses a contrast floor is moved,
//! along its own hue, until it passes; the `adjustments_are_the_documented_ones` test lists
//! every move, so a theme never drifts from its source silently.
//!
//! The two Lycoris themes are the design's token tables ([`Colors::dark`],
//! [`Colors::light`]) unchanged.
//!
//! # Accent
//!
//! [`AccentColor::Designed`](crate::AccentColor::Designed), which the default
//! `appearance.accent = "azure"` resolves to, keeps the theme's own accent: azure for
//! Lycoris, the theme's accent for a named theme. Any other accent (a curated one or the
//! desktop's) recolours the theme's accent tokens with the luminance-preserving rule of the
//! `accent` module, so it holds every contrast of that theme.
//!
//! # Cost
//!
//! Each theme's colours (and its colour-blind variant) are resolved once per process, when they
//! are first asked for, into a static table. The first window waits for the one theme it shows;
//! [`ThemeId::resolve_all`] prepares the rest for the pickers off the UI thread. After that
//! [`ThemeId::colors`] is a lookup and a theme switch is a copy into the
//! [`Theme`](crate::Theme) global; frames read that global and pay nothing for themes.
//!
//! # Adding a theme
//!
//! Add a variant with its arm in each `match` below, a data file under `themes/` with the
//! upstream URL and licence, its attribution in `assets/themes/THEME-NOTICES`, and run the
//! tests: the contrast and adjustment tests say what the derivation had to move.

mod alabaster;
mod ayu;
mod catppuccin;
mod derive;
mod dracula;
mod everforest;
mod flexoki;
mod github;
mod gruvbox;
mod horizon;
mod iceberg;
mod kanagawa;
mod night_owl;
mod nightfox;
mod nord;
mod one;
mod palette;
mod papercolor;
mod rose_pine;
mod solarized;
mod tokyo_night;
mod tomorrow;
mod vitesse;

#[cfg(test)]
mod tests;

use std::sync::OnceLock;

use derive::Diffs;
use gpui::Global;

use crate::{Appearance, Colors};
use palette::Palette;

/// A colour theme Settings offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ThemeId {
    /// The design's dark palette, the default dark theme.
    LycorisDark,
    /// GitHub's dark default theme.
    GitHubDark,
    /// One Dark.
    OneDark,
    /// Catppuccin's dark Mocha flavour.
    CatppuccinMocha,
    /// Gruvbox, dark, medium contrast.
    GruvboxDark,
    /// Solarized Dark.
    SolarizedDark,
    /// Ayu Mirage.
    AyuMirage,
    /// Tokyo Night (the night style).
    TokyoNight,
    /// Rosé Pine (the main variant).
    RosePine,
    /// Night Owl.
    NightOwl,
    /// Kanagawa Wave.
    KanagawaWave,
    /// Everforest Dark, medium contrast.
    EverforestDark,
    /// Flexoki Dark.
    FlexokiDark,
    /// Tomorrow Night.
    TomorrowNight,
    /// Vitesse Dark.
    VitesseDark,
    /// Iceberg (dark).
    IcebergDark,
    /// Nightfox.
    Nightfox,
    /// Horizon (dark).
    HorizonDark,
    /// Nord.
    Nord,
    /// GitHub's dimmed dark theme.
    GitHubDarkDimmed,
    /// Dracula.
    Dracula,
    /// The design's light palette, the default light theme.
    LycorisLight,
    /// GitHub's light default theme.
    GitHubLight,
    /// One Light.
    OneLight,
    /// Catppuccin's light Latte flavour.
    CatppuccinLatte,
    /// Gruvbox, light, medium contrast.
    GruvboxLight,
    /// Solarized Light.
    SolarizedLight,
    /// Ayu Light.
    AyuLight,
    /// Tokyo Night Light.
    TokyoNightLight,
    /// Rosé Pine Dawn.
    RosePineDawn,
    /// Light Owl (Night Owl Light).
    LightOwl,
    /// Kanagawa Lotus.
    KanagawaLotus,
    /// Everforest Light, medium contrast.
    EverforestLight,
    /// Flexoki Light.
    FlexokiLight,
    /// Tomorrow, the light theme of Tomorrow Night.
    Tomorrow,
    /// Vitesse Light.
    VitesseLight,
    /// Iceberg Light.
    IcebergLight,
    /// Dayfox, the light style of Nightfox.
    Dayfox,
    /// Horizon Bright.
    HorizonBright,
    /// Nord's palette in the bright ambiance its usage notes describe.
    NordLight,
    /// Alabaster.
    Alabaster,
    /// `PaperColor` Light.
    PaperColorLight,
}

/// The settings key both Lycoris themes use.
const LYCORIS_KEY: &str = "lycoris";

impl ThemeId {
    /// The dark themes, in the order Settings shows them.
    pub const DARK: [ThemeId; 21] = [
        ThemeId::LycorisDark,
        ThemeId::GitHubDark,
        ThemeId::OneDark,
        ThemeId::CatppuccinMocha,
        ThemeId::GruvboxDark,
        ThemeId::SolarizedDark,
        ThemeId::AyuMirage,
        ThemeId::TokyoNight,
        ThemeId::RosePine,
        ThemeId::NightOwl,
        ThemeId::KanagawaWave,
        ThemeId::EverforestDark,
        ThemeId::FlexokiDark,
        ThemeId::TomorrowNight,
        ThemeId::VitesseDark,
        ThemeId::IcebergDark,
        ThemeId::Nightfox,
        ThemeId::HorizonDark,
        ThemeId::Nord,
        ThemeId::GitHubDarkDimmed,
        ThemeId::Dracula,
    ];

    /// The light themes, in the order Settings shows them.
    pub const LIGHT: [ThemeId; 21] = [
        ThemeId::LycorisLight,
        ThemeId::GitHubLight,
        ThemeId::OneLight,
        ThemeId::CatppuccinLatte,
        ThemeId::GruvboxLight,
        ThemeId::SolarizedLight,
        ThemeId::AyuLight,
        ThemeId::TokyoNightLight,
        ThemeId::RosePineDawn,
        ThemeId::LightOwl,
        ThemeId::KanagawaLotus,
        ThemeId::EverforestLight,
        ThemeId::FlexokiLight,
        ThemeId::Tomorrow,
        ThemeId::VitesseLight,
        ThemeId::IcebergLight,
        ThemeId::Dayfox,
        ThemeId::HorizonBright,
        ThemeId::NordLight,
        ThemeId::Alabaster,
        ThemeId::PaperColorLight,
    ];

    /// Every theme: the dark ones, then the light ones.
    pub const ALL: [ThemeId; 42] = [
        ThemeId::LycorisDark,
        ThemeId::GitHubDark,
        ThemeId::OneDark,
        ThemeId::CatppuccinMocha,
        ThemeId::GruvboxDark,
        ThemeId::SolarizedDark,
        ThemeId::AyuMirage,
        ThemeId::TokyoNight,
        ThemeId::RosePine,
        ThemeId::NightOwl,
        ThemeId::KanagawaWave,
        ThemeId::EverforestDark,
        ThemeId::FlexokiDark,
        ThemeId::TomorrowNight,
        ThemeId::VitesseDark,
        ThemeId::IcebergDark,
        ThemeId::Nightfox,
        ThemeId::HorizonDark,
        ThemeId::Nord,
        ThemeId::GitHubDarkDimmed,
        ThemeId::Dracula,
        ThemeId::LycorisLight,
        ThemeId::GitHubLight,
        ThemeId::OneLight,
        ThemeId::CatppuccinLatte,
        ThemeId::GruvboxLight,
        ThemeId::SolarizedLight,
        ThemeId::AyuLight,
        ThemeId::TokyoNightLight,
        ThemeId::RosePineDawn,
        ThemeId::LightOwl,
        ThemeId::KanagawaLotus,
        ThemeId::EverforestLight,
        ThemeId::FlexokiLight,
        ThemeId::Tomorrow,
        ThemeId::VitesseLight,
        ThemeId::IcebergLight,
        ThemeId::Dayfox,
        ThemeId::HorizonBright,
        ThemeId::NordLight,
        ThemeId::Alabaster,
        ThemeId::PaperColorLight,
    ];

    /// The default theme of `appearance`: Lycoris's own.
    pub fn lycoris(appearance: Appearance) -> Self {
        match appearance {
            Appearance::Dark => ThemeId::LycorisDark,
            Appearance::Light => ThemeId::LycorisLight,
        }
    }

    /// The name Settings shows. Theme names are used only to say which theme this is.
    pub fn name(self) -> &'static str {
        match self {
            ThemeId::LycorisDark | ThemeId::LycorisLight => "Lycoris",
            ThemeId::GitHubDark => "GitHub Dark",
            ThemeId::OneDark => "One Dark",
            ThemeId::CatppuccinMocha => "Catppuccin Mocha",
            ThemeId::GruvboxDark => "Gruvbox Dark",
            ThemeId::SolarizedDark => "Solarized Dark",
            ThemeId::AyuMirage => "Ayu Mirage",
            ThemeId::TokyoNight => "Tokyo Night",
            ThemeId::RosePine => "Rosé Pine",
            ThemeId::NightOwl => "Night Owl",
            ThemeId::KanagawaWave => "Kanagawa Wave",
            ThemeId::EverforestDark => "Everforest Dark",
            ThemeId::FlexokiDark => "Flexoki Dark",
            ThemeId::TomorrowNight => "Tomorrow Night",
            ThemeId::VitesseDark => "Vitesse Dark",
            ThemeId::IcebergDark => "Iceberg Dark",
            ThemeId::Nightfox => "Nightfox",
            ThemeId::HorizonDark => "Horizon Dark",
            ThemeId::Nord => "Nord",
            ThemeId::GitHubDarkDimmed => "GitHub Dark Dimmed",
            ThemeId::Dracula => "Dracula",
            ThemeId::GitHubLight => "GitHub Light",
            ThemeId::OneLight => "One Light",
            ThemeId::CatppuccinLatte => "Catppuccin Latte",
            ThemeId::GruvboxLight => "Gruvbox Light",
            ThemeId::SolarizedLight => "Solarized Light",
            ThemeId::AyuLight => "Ayu Light",
            ThemeId::TokyoNightLight => "Tokyo Night Light",
            ThemeId::RosePineDawn => "Rosé Pine Dawn",
            ThemeId::LightOwl => "Light Owl",
            ThemeId::KanagawaLotus => "Kanagawa Lotus",
            ThemeId::EverforestLight => "Everforest Light",
            ThemeId::FlexokiLight => "Flexoki Light",
            ThemeId::Tomorrow => "Tomorrow",
            ThemeId::VitesseLight => "Vitesse Light",
            ThemeId::IcebergLight => "Iceberg Light",
            ThemeId::Dayfox => "Dayfox",
            ThemeId::HorizonBright => "Horizon Bright",
            ThemeId::NordLight => "Nord Light",
            ThemeId::Alabaster => "Alabaster",
            ThemeId::PaperColorLight => "PaperColor Light",
        }
    }

    /// The value `appearance.dark_theme` or `appearance.light_theme` stores. Both Lycoris
    /// themes are `"lycoris"`: the setting's name says which appearance it is for.
    pub fn key(self) -> &'static str {
        match self {
            ThemeId::LycorisDark | ThemeId::LycorisLight => LYCORIS_KEY,
            ThemeId::GitHubDark => "github-dark",
            ThemeId::OneDark => "one-dark",
            ThemeId::CatppuccinMocha => "catppuccin-mocha",
            ThemeId::GruvboxDark => "gruvbox-dark",
            ThemeId::SolarizedDark => "solarized-dark",
            ThemeId::AyuMirage => "ayu-mirage",
            ThemeId::TokyoNight => "tokyo-night",
            ThemeId::RosePine => "rose-pine",
            ThemeId::NightOwl => "night-owl",
            ThemeId::KanagawaWave => "kanagawa-wave",
            ThemeId::EverforestDark => "everforest-dark",
            ThemeId::FlexokiDark => "flexoki-dark",
            ThemeId::TomorrowNight => "tomorrow-night",
            ThemeId::VitesseDark => "vitesse-dark",
            ThemeId::IcebergDark => "iceberg-dark",
            ThemeId::Nightfox => "nightfox",
            ThemeId::HorizonDark => "horizon-dark",
            ThemeId::Nord => "nord",
            ThemeId::GitHubDarkDimmed => "github-dark-dimmed",
            ThemeId::Dracula => "dracula",
            ThemeId::GitHubLight => "github-light",
            ThemeId::OneLight => "one-light",
            ThemeId::CatppuccinLatte => "catppuccin-latte",
            ThemeId::GruvboxLight => "gruvbox-light",
            ThemeId::SolarizedLight => "solarized-light",
            ThemeId::AyuLight => "ayu-light",
            ThemeId::TokyoNightLight => "tokyo-night-light",
            ThemeId::RosePineDawn => "rose-pine-dawn",
            ThemeId::LightOwl => "light-owl",
            ThemeId::KanagawaLotus => "kanagawa-lotus",
            ThemeId::EverforestLight => "everforest-light",
            ThemeId::FlexokiLight => "flexoki-light",
            ThemeId::Tomorrow => "tomorrow",
            ThemeId::VitesseLight => "vitesse-light",
            ThemeId::IcebergLight => "iceberg-light",
            ThemeId::Dayfox => "dayfox",
            ThemeId::HorizonBright => "horizon-bright",
            ThemeId::NordLight => "nord-light",
            ThemeId::Alabaster => "alabaster",
            ThemeId::PaperColorLight => "papercolor-light",
        }
    }

    /// The `appearance` theme stored as `key`, or `None` for a key this version does not
    /// know (a theme from a newer version) or a theme of the other appearance.
    pub fn from_key(appearance: Appearance, key: &str) -> Option<Self> {
        let list = match appearance {
            Appearance::Dark => &Self::DARK,
            Appearance::Light => &Self::LIGHT,
        };
        list.iter().copied().find(|id| id.key() == key.trim())
    }

    /// Whether this is a dark or a light theme.
    pub fn appearance(self) -> Appearance {
        match self {
            ThemeId::LycorisDark
            | ThemeId::GitHubDark
            | ThemeId::OneDark
            | ThemeId::CatppuccinMocha
            | ThemeId::GruvboxDark
            | ThemeId::SolarizedDark
            | ThemeId::AyuMirage
            | ThemeId::TokyoNight
            | ThemeId::RosePine
            | ThemeId::NightOwl
            | ThemeId::KanagawaWave
            | ThemeId::EverforestDark
            | ThemeId::FlexokiDark
            | ThemeId::TomorrowNight
            | ThemeId::VitesseDark
            | ThemeId::IcebergDark
            | ThemeId::Nightfox
            | ThemeId::HorizonDark
            | ThemeId::Nord
            | ThemeId::GitHubDarkDimmed
            | ThemeId::Dracula => Appearance::Dark,
            ThemeId::LycorisLight
            | ThemeId::GitHubLight
            | ThemeId::OneLight
            | ThemeId::CatppuccinLatte
            | ThemeId::GruvboxLight
            | ThemeId::SolarizedLight
            | ThemeId::AyuLight
            | ThemeId::TokyoNightLight
            | ThemeId::RosePineDawn
            | ThemeId::LightOwl
            | ThemeId::KanagawaLotus
            | ThemeId::EverforestLight
            | ThemeId::FlexokiLight
            | ThemeId::Tomorrow
            | ThemeId::VitesseLight
            | ThemeId::IcebergLight
            | ThemeId::Dayfox
            | ThemeId::HorizonBright
            | ThemeId::NordLight
            | ThemeId::Alabaster
            | ThemeId::PaperColorLight => Appearance::Light,
        }
    }

    /// The theme's colours, resolved once per process (see the module docs).
    pub fn colors(self) -> &'static Colors {
        RESOLVED.get(self, Diffs::RedGreen)
    }

    /// The theme's colours with blue/orange diffs and states instead of green/red (the
    /// "Colour-blind friendly diffs" setting). Lycoris uses the design's table; a
    /// named theme lays its own blue and orange where its green and red were.
    pub fn colorblind_colors(self) -> &'static Colors {
        RESOLVED.get(self, Diffs::BlueOrange)
    }

    /// Resolves what [`Self::colors`] returns for every theme, so that Settings can show all
    /// of them at once. Takes tens of milliseconds the first time: call it off the UI thread.
    pub fn resolve_all() {
        for id in Self::ALL {
            id.colors();
        }
    }

    /// The upstream palette of a named theme, `None` for Lycoris's own.
    fn palette(self) -> Option<&'static Palette> {
        Some(match self {
            ThemeId::LycorisDark | ThemeId::LycorisLight => return None,
            ThemeId::GitHubDark => &github::DARK,
            ThemeId::OneDark => &one::DARK,
            ThemeId::CatppuccinMocha => &catppuccin::MOCHA,
            ThemeId::GruvboxDark => &gruvbox::DARK,
            ThemeId::SolarizedDark => &solarized::DARK,
            ThemeId::AyuMirage => &ayu::MIRAGE,
            ThemeId::TokyoNight => &tokyo_night::NIGHT,
            ThemeId::RosePine => &rose_pine::MAIN,
            ThemeId::NightOwl => &night_owl::DARK,
            ThemeId::KanagawaWave => &kanagawa::WAVE,
            ThemeId::EverforestDark => &everforest::DARK,
            ThemeId::FlexokiDark => &flexoki::DARK,
            ThemeId::TomorrowNight => &tomorrow::DARK,
            ThemeId::VitesseDark => &vitesse::DARK,
            ThemeId::IcebergDark => &iceberg::DARK,
            ThemeId::Nightfox => &nightfox::NIGHTFOX,
            ThemeId::HorizonDark => &horizon::DARK,
            ThemeId::Nord => &nord::DARK,
            ThemeId::GitHubDarkDimmed => &github::DIMMED,
            ThemeId::Dracula => &dracula::DARK,
            ThemeId::GitHubLight => &github::LIGHT,
            ThemeId::OneLight => &one::LIGHT,
            ThemeId::CatppuccinLatte => &catppuccin::LATTE,
            ThemeId::GruvboxLight => &gruvbox::LIGHT,
            ThemeId::SolarizedLight => &solarized::LIGHT,
            ThemeId::AyuLight => &ayu::LIGHT,
            ThemeId::TokyoNightLight => &tokyo_night::LIGHT,
            ThemeId::RosePineDawn => &rose_pine::DAWN,
            ThemeId::LightOwl => &night_owl::LIGHT,
            ThemeId::KanagawaLotus => &kanagawa::LOTUS,
            ThemeId::EverforestLight => &everforest::LIGHT,
            ThemeId::FlexokiLight => &flexoki::LIGHT,
            ThemeId::Tomorrow => &tomorrow::LIGHT,
            ThemeId::VitesseLight => &vitesse::LIGHT,
            ThemeId::IcebergLight => &iceberg::LIGHT,
            ThemeId::Dayfox => &nightfox::DAYFOX,
            ThemeId::HorizonBright => &horizon::BRIGHT,
            ThemeId::NordLight => &nord::LIGHT,
            ThemeId::Alabaster => &alabaster::LIGHT,
            ThemeId::PaperColorLight => &papercolor::LIGHT,
        })
    }

    /// The position in [`Self::ALL`].
    fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|id| *id == self)
            .unwrap_or_default()
    }

    /// Resolves the theme's colours (uncached; [`Self::colors`] caches them).
    fn resolve(self, diffs: Diffs) -> Colors {
        match (self.palette(), diffs) {
            (Some(palette), _) => derive::colors(palette, diffs).colors,
            (None, Diffs::RedGreen) => Colors::for_appearance(self.appearance()),
            (None, Diffs::BlueOrange) => {
                let appearance = self.appearance();
                Colors::for_appearance(appearance).with_colorblind_diffs(appearance)
            }
        }
    }
}

/// The colours of every theme asked for so far.
static RESOLVED: Table = Table::new();

/// The colours of each theme, in [`ThemeId::ALL`] order, with red/green and with blue/orange
/// diffs. Each is resolved on first use and boxed: the table is part of the binary's `.data`,
/// since an empty `OnceLock` is not all zeros, and with the colours in place it would take tens
/// of kilobytes there.
struct Table([[OnceLock<Box<Colors>>; 2]; ThemeId::ALL.len()]);

impl Table {
    const fn new() -> Self {
        Self([const { [const { OnceLock::new() }; 2] }; ThemeId::ALL.len()])
    }

    #[expect(
        clippy::indexing_slicing,
        reason = "`index` is a position in `ALL`, and the table has one entry per `ALL` item"
    )]
    fn get(&self, id: ThemeId, diffs: Diffs) -> &Colors {
        let [red_green, blue_orange] = &self.0[id.index()];
        let colors = match diffs {
            Diffs::RedGreen => red_green,
            Diffs::BlueOrange => blue_orange,
        };
        colors.get_or_init(|| Box::new(id.resolve(diffs)))
    }

    /// How many sets of colours it holds.
    #[cfg(test)]
    fn len(&self) -> usize {
        self.0
            .iter()
            .flatten()
            .filter(|colors| colors.get().is_some())
            .count()
    }
}

/// The user's theme for each appearance (`appearance.dark_theme`, `appearance.light_theme`).
/// Installed as a global next to [`ThemePreference`](crate::ThemePreference);
/// [`Theme::sync`](crate::Theme::sync) uses the one the resolved appearance calls for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThemeSelection {
    /// The theme used while the appearance is dark.
    pub dark: ThemeId,
    /// The theme used while the appearance is light.
    pub light: ThemeId,
}

impl Default for ThemeSelection {
    fn default() -> Self {
        Self {
            dark: ThemeId::LycorisDark,
            light: ThemeId::LycorisLight,
        }
    }
}

impl Global for ThemeSelection {}

impl ThemeSelection {
    /// The theme for `appearance`.
    pub fn for_appearance(self, appearance: Appearance) -> ThemeId {
        match appearance {
            Appearance::Dark => self.dark,
            Appearance::Light => self.light,
        }
    }
}
