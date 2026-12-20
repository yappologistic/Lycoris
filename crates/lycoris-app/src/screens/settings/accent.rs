//! The accent rows of Settings → Appearance: a swatch per curated accent, and a toggle that
//! follows the desktop's accent colour instead ([`DesktopAccent`](crate::DesktopAccent)).
//!
//! Choosing a swatch turns following the desktop off; turning it off returns to azure. While
//! the desktop is followed no swatch is marked, and the hint names what is shown.
//!
//! The first swatch ("azure", the default) is the colour theme's designed accent: azure for
//! Lycoris's own themes, the theme's own accent (Dracula's purple, Catppuccin's mauve) for a
//! named one, where its tooltip reads "Theme accent". The other swatches recolour the
//! theme's accent tokens, keeping their luminance.

use gpui::{
    App, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _,
};
use lycoris_store::AccentSetting;
use lycoris_theme::{Accent, AccentColor, ActiveTheme as _, ThemeId, metrics};
use lycoris_ui::{Toggle, Tooltip};

use super::pages::update;
use super::rows::{Item, Row};
use crate::AppState;

/// The setting value of a curated accent.
fn setting(accent: Accent) -> AccentSetting {
    match accent {
        Accent::Azure => AccentSetting::Azure,
        Accent::Teal => AccentSetting::Teal,
        Accent::Indigo => AccentSetting::Indigo,
        Accent::Pink => AccentSetting::Pink,
        Accent::Orange => AccentSetting::Orange,
        Accent::Slate => AccentSetting::Slate,
    }
}

fn current(cx: &App) -> AccentSetting {
    AppState::global(cx)
        .settings
        .read(cx)
        .settings()
        .appearance
        .accent
}

/// The swatch row.
pub(super) fn swatches(cx: &App) -> Item {
    let current = current(cx);
    let theme = cx.theme();
    // Swatches show each accent on the current colour theme's own tokens (before the
    // user's accent is applied), so the first one is that theme's designed accent.
    let designed = theme.id.colors();
    let named_theme = !matches!(theme.id, ThemeId::LycorisDark | ThemeId::LycorisLight);
    let ring = theme.colors.border_strong;
    let strip = div()
        .flex()
        .items_center()
        .gap_1()
        .children(Accent::ALL.into_iter().map(|accent| {
            let value = setting(accent);
            let selected = value == current;
            let color = AccentColor::from(accent).solid_on(designed);
            let name = accent.name();
            // A named theme's designed accent is its own, not azure.
            let tooltip = if accent == Accent::Azure && named_theme {
                "Theme accent"
            } else {
                name
            };
            div()
                .id(SharedString::from(format!("accent-{name}")))
                .debug_selector(move || format!("accent-{name}"))
                .p_0p5()
                .rounded_full()
                .border(metrics::FOCUS_RING_WIDTH)
                .border_color(if selected {
                    color
                } else {
                    gpui::transparent_black()
                })
                .when(!selected, |swatch| {
                    swatch.hover(move |style| style.border_color(ring))
                })
                .cursor_pointer()
                .tooltip(Tooltip::builder(tooltip, None))
                .on_click(move |_, _, cx| {
                    update(cx, |settings| settings.appearance.accent = value);
                })
                .child(
                    div()
                        .size(metrics::ACCENT_SWATCH_SIZE)
                        .rounded_full()
                        .bg(color),
                )
        }));
    Row::new("appearance-accent", "Accent", strip.into_any_element())
        .hint("Selections, focus rings, checkboxes and links")
        .keywords("accent colour color highlight tint")
        .into()
}

/// The "Follow desktop accent" row.
pub(super) fn follow_desktop(cx: &App) -> Item {
    let following = current(cx) == AccentSetting::Desktop;
    let known = cx
        .try_global::<crate::DesktopAccent>()
        .is_some_and(|desktop| desktop.0.is_some());
    let lycoris = matches!(cx.theme().id, ThemeId::LycorisDark | ThemeId::LycorisLight);
    let hint = match (following, known, lycoris) {
        (true, false, true) => "The desktop has no accent colour, so azure is shown",
        (true, false, false) => "The desktop has no accent colour, so the theme's own is shown",
        _ => "Uses the accent colour chosen in the desktop's settings",
    };
    Row::new(
        "appearance-accent-desktop",
        "Follow desktop accent",
        Toggle::new("appearance-accent-desktop-toggle", following).on_change(|on, _, cx| {
            update(cx, |settings| {
                settings.appearance.accent = if on {
                    AccentSetting::Desktop
                } else {
                    AccentSetting::Azure
                };
            });
        }),
    )
    .hint(hint)
    .keywords("accent colour color desktop system portal")
    .into()
}
