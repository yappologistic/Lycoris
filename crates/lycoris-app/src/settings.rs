//! Applying the settings the application frame owns: theme (light, dark or the desktop's,
//! and the colour theme for each), accent, fonts, the interface size, the row density, and
//! the reading aids (date style, link underline, digit grouping).
//!
//! The settings themselves live in `lycoris-state`'s [`SettingsModel`] (in [`AppState`]),
//! which loads, saves and reloads `settings.toml`. [`init`] applies its appearance before
//! the first window opens and observes it: any change, from the Settings screen, zoom or a
//! hand edit picked up on window focus, applies to every window at once. Zoom changes
//! `ui_size` through the model, which saves the file in the background.
//!
//! A chosen font that is not installed renders as the bundled one, with a notice and a log
//! line once per family and session; the setting itself stays, so the font returns once it
//! is installed.
//!
//! Start-up never waits for the system fonts. The installed families are read once, in the
//! background (`fonts::installed_families`); until they are known a font setting that names
//! a family renders as the bundled one, and the appearance is applied again when they arrive.

use std::collections::HashSet;

use gpui::{App, BorrowAppContext as _, Context, Entity, Global, SharedString};
use lycoris_state::{NewNotice, SettingsModel};
use lycoris_store::{
    AccentSetting, AppearanceSettings, DateSetting, DensitySetting, FontChoice, ThemeSetting,
};
use lycoris_theme::{
    Accent, AccentColor, ActiveTheme as _, Appearance, ColorblindDiffs, Density, Theme, ThemeId,
    ThemePreference, ThemeSelection, Typography,
};

use crate::AppState;
use crate::clock::DateStyle;
use crate::numbers::DigitGrouping;
use crate::screens::settings::fonts::{self, FontRole};

/// Applies the settings' appearance now and whenever it changes.
pub(crate) fn init(settings: &Entity<SettingsModel>, cx: &mut App) {
    let mut applied = settings.read(cx).settings().appearance.clone();
    apply_appearance(&applied, cx);
    cx.observe(settings, move |settings, cx| {
        let appearance = &settings.read(cx).settings().appearance;
        if *appearance != applied {
            applied = appearance.clone();
            apply_appearance(&applied, cx);
        }
    })
    .detach();
}

/// Installs the theme preference and the typography `appearance` describes.
fn apply_appearance(appearance: &AppearanceSettings, cx: &mut App) {
    cx.set_global(match appearance.theme {
        ThemeSetting::System => ThemePreference::System,
        ThemeSetting::Light => ThemePreference::Light,
        ThemeSetting::Dark => ThemePreference::Dark,
    });
    cx.set_global(ColorblindDiffs(appearance.colorblind_diffs));
    cx.set_global(theme_selection(appearance));
    let accent = accent_color(appearance.accent, cx);
    cx.set_global(accent);
    Theme::sync(cx.window_appearance(), cx);
    let typography = Typography {
        ui_family: font_family(
            &appearance.ui_font,
            lycoris_assets::UI_FONT_FAMILY,
            FontRole::Interface,
            cx,
        ),
        code_family: font_family(
            &appearance.code_font,
            lycoris_assets::CODE_FONT_FAMILY,
            FontRole::Code,
            cx,
        ),
        ui_size: appearance.ui_size,
        code_size: appearance.code_size,
        density: density(appearance.density),
    };
    cx.update_global::<Theme, _>(|theme, _| theme.typography = typography);
    apply_reading_aids(appearance, cx);
}

/// Runs `on_change` on the calling entity whenever what sizes its rows changes: the density,
/// the fonts or their sizes (the theme's typography). A view that keeps measured row heights
/// (a `gpui::list`, a cache of shaped lines) lets them go there, so no height measured at
/// the old density outlives the setting. Colour changes do not call it. The observation
/// lasts as long as the entity.
pub(crate) fn on_row_metrics_change<T: 'static>(
    cx: &mut Context<'_, T>,
    mut on_change: impl FnMut(&mut T, &mut Context<'_, T>) + 'static,
) {
    let mut seen = cx.theme().typography.clone();
    cx.observe_global::<Theme>(move |this, cx| {
        if cx.theme().typography != seen {
            seen = cx.theme().typography.clone();
            on_change(this, cx);
        }
    })
    .detach();
}

/// Lets go of every row height `list` measured or was hinted, for an
/// [`on_row_metrics_change`] callback, keeping the row at the top of the viewport.
///
/// `ListState::remeasure` is not enough: it keeps each measured row's height as that row's
/// hint, so rows off screen would keep the old density's height (and the scrollbar the old
/// extent) until drawn again. Replacing every row forgets heights and hints
/// alike; a list that hints its unmeasured rows hints them again after this.
pub(crate) fn forget_row_heights(list: &gpui::ListState) {
    let top = list.logical_scroll_top();
    let count = list.item_count();
    list.splice(0..count, count);
    list.scroll_to(top);
}

/// Whether links in comment and description text are underlined (Settings → Appearance →
/// "Underline links"), so they do not rely on colour alone. A GPUI global the Markdown view
/// reads while it draws; without one, links are not underlined.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UnderlineLinks(pub bool);

impl Global for UnderlineLinks {}

/// Installs the date style, the link underline and the digit grouping `appearance` asks for.
/// Views read these globals while they draw, so when one changed every window is redrawn
/// once; nothing is read from git or GitHub again.
fn apply_reading_aids(appearance: &AppearanceSettings, cx: &mut App) {
    let dates = match appearance.dates {
        DateSetting::Relative => DateStyle::Relative,
        DateSetting::Absolute => DateStyle::Absolute,
        DateSetting::Both => DateStyle::Both,
    };
    let underline = UnderlineLinks(appearance.underline_links);
    let grouping = DigitGrouping(appearance.thousands_separator);
    let changed = cx.try_global::<DateStyle>() != Some(&dates)
        || cx.try_global::<UnderlineLinks>() != Some(&underline)
        || cx.try_global::<DigitGrouping>() != Some(&grouping);
    if changed {
        cx.set_global(dates);
        cx.set_global(underline);
        cx.set_global(grouping);
        cx.refresh_windows();
    }
}

/// The theme's density for the `appearance.density` setting. It rides in the typography, so
/// the one theme change above redraws every row, header and diff line at the new size; no
/// repository or GitHub data is read again.
pub(crate) fn density(setting: DensitySetting) -> Density {
    match setting {
        DensitySetting::Compact => Density::Compact,
        DensitySetting::Default => Density::Default,
        DensitySetting::Comfortable => Density::Comfortable,
    }
}

/// The dark and light colour themes `appearance` names. A key this version does not know
/// (a theme from a newer version) shows Lycoris's own theme and is logged; the setting keeps
/// it.
pub(crate) fn theme_selection(appearance: &AppearanceSettings) -> ThemeSelection {
    let pick = |theme: Appearance, key: &str| {
        ThemeId::from_key(theme, key).unwrap_or_else(|| {
            tracing::warn!(key, "unknown {theme:?} colour theme; using Lycoris");
            ThemeId::lycoris(theme)
        })
    };
    ThemeSelection {
        dark: pick(Appearance::Dark, &appearance.dark_theme),
        light: pick(Appearance::Light, &appearance.light_theme),
    }
}

/// The accent `setting` resolves to: a curated one, or the desktop's ([`DesktopAccent`]),
/// azure while the desktop has none.
///
/// [`DesktopAccent`]: crate::DesktopAccent
fn accent_color(setting: AccentSetting, cx: &App) -> AccentColor {
    let curated = match setting {
        AccentSetting::Azure => Accent::Azure,
        AccentSetting::Teal => Accent::Teal,
        AccentSetting::Indigo => Accent::Indigo,
        AccentSetting::Pink => Accent::Pink,
        AccentSetting::Orange => Accent::Orange,
        AccentSetting::Slate => Accent::Slate,
        AccentSetting::Desktop => {
            return cx
                .try_global::<crate::DesktopAccent>()
                .and_then(|desktop| desktop.0)
                .unwrap_or_default();
        }
    };
    curated.into()
}

/// Applies the current settings' appearance again, after something it depends on changed
/// (the desktop fonts or the desktop's accent arrived).
pub(crate) fn reapply_appearance(cx: &mut App) {
    let appearance = AppState::global(cx)
        .settings
        .read(cx)
        .settings()
        .appearance
        .clone();
    apply_appearance(&appearance, cx);
}

/// Resolves a font choice to a family the text system has, falling back to the bundled
/// family with a warning. The desktop font is read in the background the first time it is
/// needed; the bundled family renders until it arrives.
fn font_family(
    choice: &FontChoice,
    bundled: &'static str,
    role: FontRole,
    cx: &mut App,
) -> SharedString {
    match choice {
        FontChoice::Bundled => bundled.into(),
        FontChoice::Desktop => {
            let Some(desktop) = fonts::desktop_fonts(cx) else {
                return bundled.into();
            };
            if let Some(family) = desktop.family(role) {
                installed_or_bundled(family, bundled, cx)
            } else {
                tracing::warn!("the desktop names no {role:?} font; using {bundled}");
                bundled.into()
            }
        }
        FontChoice::Family(family) => installed_or_bundled(family, bundled, cx),
    }
}

/// `family` when it is installed; otherwise the `bundled` family, reported once. While the
/// installed families are still being read it is the bundled family, unreported: the
/// appearance is applied again when they arrive.
fn installed_or_bundled(family: &str, bundled: &'static str, cx: &mut App) -> SharedString {
    match fonts::installed_families(cx) {
        Some(installed) if installed.iter().any(|name| name == family) => family.to_owned().into(),
        Some(_) => {
            report_missing(family, bundled, cx);
            bundled.into()
        }
        None => bundled.into(),
    }
}

/// The missing font families already reported this session.
#[derive(Default)]
struct ReportedMissing(HashSet<String>);

impl Global for ReportedMissing {}

/// The first time this session that `family` turns out not to be installed, logs it and says
/// so in a notice. The appearance is applied on every settings change, so later calls for the
/// same family do nothing.
fn report_missing(family: &str, bundled: &str, cx: &mut App) {
    if !cx
        .default_global::<ReportedMissing>()
        .0
        .insert(family.to_owned())
    {
        return;
    }
    tracing::warn!(%family, "font family not installed; using {bundled}");
    let notices = AppState::global(cx).notices.clone();
    notices.update(cx, |notices, cx| {
        notices.post(
            NewNotice::warning(format!(
                "The font “{family}” isn't installed; showing {bundled} until it is"
            )),
            cx,
        );
    });
}

/// A zoom step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Zoom {
    /// One point larger.
    In,
    /// One point smaller.
    Out,
    /// Back to the default size.
    Reset,
}

/// Changes the interface size by one step within `AppearanceSettings::UI_SIZE_RANGE`. The
/// settings model saves it, and the observer installed at startup applies it to every
/// window.
pub fn zoom(step: Zoom, cx: &mut App) {
    let settings = AppState::global(cx).settings.clone();
    settings.update(cx, |settings, cx| {
        settings.update(
            |settings| {
                let current = settings.appearance.ui_size;
                let range = AppearanceSettings::UI_SIZE_RANGE;
                settings.appearance.ui_size = match step {
                    Zoom::In => current + 1.0,
                    Zoom::Out => current - 1.0,
                    Zoom::Reset => AppearanceSettings::default().ui_size,
                }
                .clamp(*range.start(), *range.end());
            },
            cx,
        );
    });
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use gpui::{
        Context, IntoElement, ListAlignment, ListOffset, ListState, ParentElement as _, Render,
        Styled as _, Window, div, list, px,
    };

    use super::forget_row_heights;

    const ROWS: usize = 200;
    /// [`ROWS`] as a length.
    const ROWS_F32: f32 = 200.;

    /// A list of `ROWS` rows, each `height` tall.
    struct Rows {
        list: ListState,
        height: Rc<Cell<f32>>,
    }

    impl Render for Rows {
        fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
            let height = self.height.clone();
            div().size_full().child(
                list(self.list.clone(), move |_, _, _| {
                    div().h(px(height.get())).w_full().into_any_element()
                })
                .size_full(),
            )
        }
    }

    /// After every row was measured, forgetting lets go of the off-screen
    /// rows' heights too (`ListState::remeasure` kept them as hints, so the scroll extent
    /// stayed the old density's), and the row at the top stays at the top.
    #[gpui::test]
    fn forgetting_row_heights_lets_go_of_rows_off_screen_and_keeps_the_top_row(
        cx: &mut gpui::TestAppContext,
    ) {
        let list = ListState::new(ROWS, ListAlignment::Top, px(0.));
        let height = Rc::new(Cell::new(40.));
        let (_, cx) = cx.add_window_view({
            let (list, height) = (list.clone(), height.clone());
            move |_, _| Rows { list, height }
        });
        let frame = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
        };
        // Draw every row once, so every row holds a measured height.
        for item_ix in (0..ROWS).step_by(5) {
            list.scroll_to(ListOffset {
                item_ix,
                offset_in_item: px(0.),
            });
            frame(cx);
        }
        let measured = list.max_offset_for_scrollbar().y;
        assert!(measured > px(40. * ROWS_F32 / 2.), "measured: {measured:?}");

        list.scroll_to(ListOffset {
            item_ix: 50,
            offset_in_item: px(0.),
        });
        frame(cx);
        height.set(20.);
        forget_row_heights(&list);
        frame(cx);
        assert_eq!(list.logical_scroll_top().item_ix, 50, "the top row stays");
        let after = list.max_offset_for_scrollbar().y;
        assert!(
            after < measured / 2.,
            "no row off screen keeps its old height: {after:?}, all measured at 40 px: \
             {measured:?}"
        );
    }
}
