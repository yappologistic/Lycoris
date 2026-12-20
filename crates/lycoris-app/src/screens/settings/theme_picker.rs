//! The colour theme rows of Settings → Appearance: a card per dark theme and per light theme
//! (`appearance.dark_theme`, `appearance.light_theme`), each a miniature in that theme's own
//! colours.
//!
//! The light / dark / match-desktop choice above them picks which of the two is shown;
//! following the desktop switches between the two picks. A click writes the setting, which
//! applies to every window in the same update (`crate::settings`).

use gpui::{
    AnyElement, App, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _,
};
use lycoris_store::{AppearanceSettings, Settings};
use lycoris_theme::{ActiveTheme as _, Appearance, Colors, ThemeId, metrics};
use lycoris_ui::{StyledExt as _, Tooltip};

use super::pages::update;
use super::rows::Item;
use crate::AppState;

/// The "Dark theme" and "Light theme" blocks.
pub(super) fn rows(cx: &App) -> [Item; 2] {
    let appearance = &AppState::global(cx).settings.read(cx).settings().appearance;
    let selection = crate::settings::theme_selection(appearance);
    [
        Item::Block {
            keywords: "dark theme colour color scheme palette github dimmed one catppuccin \
                       mocha gruvbox solarized ayu mirage tokyo night rose pine night owl \
                       kanagawa wave everforest flexoki tomorrow vitesse iceberg nightfox \
                       horizon nord dracula",
            element: cards(Appearance::Dark, selection.dark, cx),
        },
        Item::Block {
            keywords: "light theme colour color scheme palette github one catppuccin latte \
                       gruvbox solarized ayu tokyo night rose pine dawn light owl kanagawa lotus \
                       everforest flexoki tomorrow vitesse iceberg dayfox horizon bright nord \
                       alabaster papercolor paper",
            element: cards(Appearance::Light, selection.light, cx),
        },
    ]
}

/// The heading and the cards of one appearance's themes, `current` marked.
fn cards(appearance: Appearance, current: ThemeId, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let colors = theme.colors;
    let typography = theme.typography.clone();
    let (heading, list) = match appearance {
        Appearance::Dark => ("Dark theme", ThemeId::DARK),
        Appearance::Light => ("Light theme", ThemeId::LIGHT),
    };
    div()
        .flex()
        .flex_col()
        .gap_3()
        .pt_2()
        .pb_3()
        .child(
            div()
                .type_style(typography.md())
                .text_color(colors.text_primary)
                .child(heading),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_3()
                .children(list.into_iter().map(|id| card(id, id == current, cx))),
        )
        .into_any_element()
}

/// One theme's card: a miniature in its colours and its name below.
fn card(id: ThemeId, selected: bool, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let ring = theme.colors.border_strong;
    let focus = theme.colors.accent_focus;
    let label_color = if selected {
        theme.colors.text_primary
    } else {
        theme.colors.text_secondary
    };
    let typography = theme.typography.clone();
    let selector = format!("theme-card-{}-{:?}", id.key(), id.appearance()).to_lowercase();
    let key = id.key();
    let appearance = id.appearance();
    div()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector)
        .flex()
        .flex_col()
        .items_center()
        .gap_1p5()
        .w(metrics::THEME_CARD_WIDTH)
        .cursor_pointer()
        .tooltip(Tooltip::builder(id.name(), None))
        .on_click(move |_, _, cx| {
            update(cx, |settings| set_theme(settings, appearance, key));
        })
        .child(
            div()
                .w(metrics::THEME_CARD_WIDTH)
                .h(metrics::THEME_CARD_HEIGHT)
                .rounded(metrics::RADIUS_LG)
                .overflow_hidden()
                .border(metrics::FOCUS_RING_WIDTH)
                // The accent ring marks the chosen theme, as on the theme thumbnails above;
                // a miniature is set off by its own desk colour.
                .border_color(if selected {
                    focus
                } else {
                    gpui::transparent_black()
                })
                .when(!selected, |card| {
                    card.hover(move |style| style.border_color(ring))
                })
                .child(miniature(id.colors())),
        )
        .child(
            div()
                .w_full()
                .text_center()
                .type_style(typography.xs())
                .text_color(label_color)
                .child(id.name()),
        )
        .into_any_element()
}

/// Writes `key` as `appearance`'s theme.
fn set_theme(settings: &mut Settings, appearance: Appearance, key: &str) {
    let slot = match appearance {
        Appearance::Dark => &mut settings.appearance.dark_theme,
        Appearance::Light => &mut settings.appearance.light_theme,
    };
    key.clone_into(slot);
}

/// A miniature window in `colors`: the desk around a sheet with three lines of code in the
/// theme's keyword, function and string colours, and an accent mark.
fn miniature(colors: &Colors) -> gpui::Div {
    let line =
        |color, width: fn(gpui::Div) -> gpui::Div| width(div().h_1().rounded_full().bg(color));
    div().size_full().flex().bg(colors.bg_app).p_1().child(
        div()
            .flex_1()
            .flex()
            .flex_col()
            .gap_1()
            .p_1p5()
            .rounded(metrics::RADIUS_SM)
            .bg(colors.bg_panel)
            .child(line(colors.syn_keyword, gpui::Styled::w_1_2))
            .child(line(colors.syn_function, gpui::Styled::w_3_4))
            .child(line(colors.syn_string, gpui::Styled::w_2_3))
            .child(line(colors.accent_solid, gpui::Styled::w_1_4)),
    )
}

/// The colours of the theme `appearance` names for `kind`, for previews elsewhere on the page.
pub(super) fn picked_colors(appearance: &AppearanceSettings, kind: Appearance) -> &'static Colors {
    crate::settings::theme_selection(appearance)
        .for_appearance(kind)
        .colors()
}
