//! The settings pages and the rows of the pages that only edit `settings.toml`: General,
//! Appearance and Editor and terminal. Git, Accounts and Advanced have their own modules.
//!
//! Every control writes through the settings model, which clamps the value, notifies (so it
//! applies live) and saves in the background without losing the file's comments.

use gpui::{
    AnyElement, App, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, div,
};
use lycoris_store::{
    AppearanceSettings, DateSetting, DensitySetting, DiffSettings, DiffView, Settings, StagingMode,
    SwitchWithChanges, ThemeSetting,
};
use lycoris_theme::{ActiveTheme as _, Appearance, Colors, metrics};
use lycoris_ui::{Segmented, Select, StyledExt as _, TextInput, Toggle};

use super::font_picker::FontPicker;
use super::rows::{Item, Row, Stepper};
use crate::AppState;

/// A page of the Settings screen, in navigation order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Page {
    /// Branch switching, fetching, staging and the clone folder.
    General,
    /// Theme, fonts and how diffs look.
    Appearance,
    /// Identity, signing, the default branch and pulling.
    Git,
    /// GitHub accounts.
    Accounts,
    /// The external editor and terminal.
    Integrations,
    /// Which inbox events raise a desktop notification.
    Notifications,
    /// The active repository's undo history, the GitHub cache and unsent changes, the logs
    /// folder and the keymap file.
    Advanced,
}

impl Page {
    /// Every page, in navigation order.
    pub const ALL: [Page; 7] = [
        Page::General,
        Page::Appearance,
        Page::Git,
        Page::Accounts,
        Page::Integrations,
        Page::Notifications,
        Page::Advanced,
    ];

    /// The page's name in the navigation and its title.
    pub fn title(self) -> &'static str {
        match self {
            Page::General => "General",
            Page::Appearance => "Appearance",
            Page::Git => "Git",
            Page::Accounts => "Accounts",
            Page::Integrations => "Editor and terminal",
            Page::Notifications => "Notifications",
            Page::Advanced => "Advanced",
        }
    }

    /// The id used in element ids and test selectors.
    pub fn id(self) -> &'static str {
        match self {
            Page::General => "general",
            Page::Appearance => "appearance",
            Page::Git => "git",
            Page::Accounts => "accounts",
            Page::Integrations => "integrations",
            Page::Notifications => "notifications",
            Page::Advanced => "advanced",
        }
    }
}

/// Changes the settings with `change`; the model saves and every observer applies it.
pub(crate) fn update(cx: &mut App, change: impl FnOnce(&mut Settings)) {
    let settings = AppState::global(cx).settings.clone();
    settings.update(cx, |settings, cx| settings.update(change, cx));
}

fn settings(cx: &App) -> &Settings {
    AppState::global(cx).settings.read(cx).settings()
}

/// The density choices, in the order of the segmented control.
const DENSITIES: [DensitySetting; 3] = [
    DensitySetting::Compact,
    DensitySetting::Default,
    DensitySetting::Comfortable,
];

/// The date styles, in the order of the segmented control.
const DATES: [DateSetting; 3] = [
    DateSetting::Relative,
    DateSetting::Absolute,
    DateSetting::Both,
];

/// The auto-fetch choices, in minutes (0 is off).
const FETCH_MINUTES: [u32; 6] = [0, 5, 10, 15, 30, 60];

fn fetch_label(minutes: u32) -> String {
    match minutes {
        0 => "Off".to_owned(),
        1 => "Every minute".to_owned(),
        60 => "Every hour".to_owned(),
        minutes => format!("Every {minutes} minutes"),
    }
}

/// General.
pub(crate) fn general(clone_folder: &Entity<TextInput>, cx: &App) -> Vec<Item> {
    let behaviour = &settings(cx).behaviour;
    let switch = match behaviour.on_switch_with_changes {
        SwitchWithChanges::Ask => 0,
        SwitchWithChanges::Bring => 1,
        SwitchWithChanges::Stash => 2,
    };
    let mut minutes: Vec<u32> = FETCH_MINUTES.to_vec();
    if !minutes.contains(&behaviour.auto_fetch_minutes) {
        minutes.push(behaviour.auto_fetch_minutes);
        minutes.sort_unstable();
    }
    let fetch_index = minutes
        .iter()
        .position(|minutes| *minutes == behaviour.auto_fetch_minutes);
    let fetch = minutes.iter().fold(
        Select::new("general-fetch-select")
            .width(metrics::SETTINGS_CONTROL_WIDTH)
            .selected(fetch_index),
        |select, minutes| select.option(fetch_label(*minutes)),
    );
    let fetch_minutes = minutes.clone();
    vec![
        Item::Section("Branches"),
        Row::new(
            "general-switch",
            "When switching branches with changes",
            Select::new("general-switch-select")
                .width(metrics::SETTINGS_CONTROL_WIDTH)
                .option("Ask each time")
                .option("Bring them along")
                .option("Stash them")
                .selected(Some(switch))
                .on_select(|index, _, cx| {
                    let choice = match index {
                        1 => SwitchWithChanges::Bring,
                        2 => SwitchWithChanges::Stash,
                        _ => SwitchWithChanges::Ask,
                    };
                    update(cx, |settings| {
                        settings.behaviour.on_switch_with_changes = choice;
                    });
                }),
        )
        .hint("Stashed changes come back when you return to the branch")
        .keywords("checkout switch stash uncommitted")
        .into(),
        Row::new(
            "general-fetch",
            "Fetch in the background",
            fetch.on_select(move |index, _, cx| {
                if let Some(minutes) = fetch_minutes.get(index).copied() {
                    update(cx, |settings| {
                        settings.behaviour.auto_fetch_minutes = minutes;
                    });
                }
            }),
        )
        .hint("Keeps ahead and behind counts current")
        .keywords("auto fetch remote interval minutes")
        .into(),
        // The power saver pauses background fetching.
        Row::new(
            "general-fetch-power-saver",
            "Pause while the power saver is on",
            Toggle::new(
                "general-fetch-power-saver-toggle",
                behaviour.pause_fetch_on_power_saver,
            )
            .disabled(behaviour.auto_fetch_minutes == 0)
            .on_change(|on, _, cx| {
                update(cx, |settings| {
                    settings.behaviour.pause_fetch_on_power_saver = on;
                });
            }),
        )
        .nested()
        // A disabled control says why.
        .hint(if behaviour.auto_fetch_minutes == 0 {
            "Background fetching is off"
        } else {
            "No background fetch while the desktop's power saver is on; fetching by hand \
             still works"
        })
        .keywords("battery power saver profile laptop fetch pause")
        .into(),
        Item::Section("Changes"),
        Row::new(
            "general-staging",
            "Staging",
            Segmented::new("general-staging-mode")
                .segment("Simple")
                .segment("Split")
                .selected(usize::from(behaviour.staging_mode == StagingMode::Split))
                .on_select(|index, _, cx| {
                    let mode = if index == 1 {
                        StagingMode::Split
                    } else {
                        StagingMode::Simple
                    };
                    update(cx, |settings| settings.behaviour.staging_mode = mode);
                }),
        )
        .hint("Split lists staged and unstaged changes separately")
        .keywords("index stage checkbox")
        .into(),
        Row::new(
            "general-stage-new",
            "Stage new changes",
            Toggle::new("general-stage-new-toggle", behaviour.stage_new_changes).on_change(
                |on, _, cx| update(cx, |settings| settings.behaviour.stage_new_changes = on),
            ),
        )
        .hint("Files that change while Lycoris is open are staged")
        .keywords("auto stage index")
        .into(),
        Row::new(
            "general-ask-hidden",
            "Ask before committing files hidden by the filter",
            Toggle::new(
                "general-ask-hidden-toggle",
                behaviour.ask_before_committing_hidden,
            )
            .on_change(|on, _, cx| {
                update(cx, |settings| {
                    settings.behaviour.ask_before_committing_hidden = on;
                });
            }),
        )
        .hint("Staged files the list's filter hides are named before they are committed")
        .keywords("filter hidden staged confirm commit")
        .into(),
        Item::Section("Cloning"),
        Row::new(
            "general-clone-folder",
            "Clone into",
            text_field(clone_folder),
        )
        .hint("The folder new clones go in; ~ is your home folder")
        .keywords("clone folder directory path")
        .into(),
    ]
}

/// Appearance.
pub(crate) fn appearance(
    ui_font: &Entity<FontPicker>,
    code_font: &Entity<FontPicker>,
    cx: &App,
) -> Vec<Item> {
    let settings = settings(cx);
    let appearance = &settings.appearance;
    let diff = &settings.diff;
    let ui_range = AppearanceSettings::UI_SIZE_RANGE;
    let code_range = AppearanceSettings::CODE_SIZE_RANGE;
    let tab_range = DiffSettings::TAB_WIDTH_RANGE;
    let [dark_themes, light_themes] = super::theme_picker::rows(cx);
    vec![
        Item::Section("Theme"),
        Item::Block {
            keywords: "theme dark light system match desktop colour scheme",
            element: theme_choices(appearance, cx),
        },
        dark_themes,
        light_themes,
        super::accent::swatches(cx),
        super::accent::follow_desktop(cx),
        Item::Section("Fonts"),
        Row::new(
            "appearance-ui-font",
            "Interface font",
            font_control(
                ui_font,
                Stepper::new("ui-size", size_label(appearance.ui_size), |step, _, cx| {
                    update(cx, |settings| {
                        settings.appearance.ui_size += direction(step);
                    });
                })
                .limits(
                    appearance.ui_size > *ui_range.start(),
                    appearance.ui_size < *ui_range.end(),
                ),
            ),
        )
        .hint(format!(
            "Any installed font, or the bundled {}",
            lycoris_assets::UI_FONT_FAMILY
        ))
        .keywords("typeface family size zoom desktop")
        .into(),
        Row::new(
            "appearance-code-font",
            "Code font",
            font_control(
                code_font,
                Stepper::new(
                    "code-size",
                    size_label(appearance.code_size),
                    |step, _, cx| {
                        update(cx, |settings| {
                            settings.appearance.code_size += 0.5 * direction(step);
                        });
                    },
                )
                .limits(
                    appearance.code_size > *code_range.start(),
                    appearance.code_size < *code_range.end(),
                ),
            ),
        )
        .hint("Diffs, commit hashes and logs")
        .keywords("typeface family monospace size")
        .into(),
        Row::new(
            "appearance-ligatures",
            "Ligatures in code",
            Toggle::new("appearance-ligatures-toggle", appearance.ligatures).on_change(
                |on, _, cx| {
                    update(cx, |settings| {
                        settings.appearance.ligatures = on;
                        // Diffs follow only while code ligatures are on.
                        if !on {
                            settings.appearance.ligatures_in_diffs = false;
                        }
                    });
                },
            ),
        )
        .hint("Off shows every character as it is in the file")
        .keywords("ligature calt arrows")
        .into(),
        Row::new(
            "appearance-ligatures-diffs",
            "Ligatures in diffs",
            Toggle::new(
                "appearance-ligatures-diffs-toggle",
                appearance.ligatures_in_diffs,
            )
            .disabled(!appearance.ligatures)
            .on_change(|on, _, cx| {
                update(cx, |settings| settings.appearance.ligatures_in_diffs = on);
            }),
        )
        // A disabled control says why.
        .hint(if appearance.ligatures {
            "A changed character can hide inside a ligature"
        } else {
            "Turn on ligatures first"
        })
        .keywords("ligature diff calt")
        .into(),
        Item::Section("Lists and text"),
        Row::new(
            "appearance-density",
            "Density",
            Segmented::new("appearance-density-mode")
                .segment("Compact")
                .segment("Default")
                .segment("Comfortable")
                .selected(
                    DENSITIES
                        .iter()
                        .position(|density| *density == appearance.density)
                        .unwrap_or(1),
                )
                .on_select(|index, _, cx| {
                    if let Some(density) = DENSITIES.get(index).copied() {
                        update(cx, |settings| settings.appearance.density = density);
                    }
                }),
        )
        .hint("Height of rows, panel headers and diff lines")
        .keywords("density compact comfortable row height spacing")
        .into(),
        Row::new(
            "appearance-dates",
            "Dates",
            Segmented::new("appearance-dates-mode")
                .segment("Relative")
                .segment("Absolute")
                .segment("Both")
                .selected(
                    DATES
                        .iter()
                        .position(|dates| *dates == appearance.dates)
                        .unwrap_or(0),
                )
                .on_select(|index, _, cx| {
                    if let Some(dates) = DATES.get(index).copied() {
                        update(cx, |settings| settings.appearance.dates = dates);
                    }
                }),
        )
        .hint("Hover a time for the exact date")
        .keywords("date time relative absolute ago timestamp")
        .into(),
        Row::new(
            "appearance-underline-links",
            "Underline links",
            Toggle::new(
                "appearance-underline-links-toggle",
                appearance.underline_links,
            )
            .on_change(|on, _, cx| {
                update(cx, |settings| settings.appearance.underline_links = on);
            }),
        )
        .hint("In comments and descriptions, so links don't rely on colour")
        .keywords("accessibility link underline colour color")
        .into(),
        Row::new(
            "appearance-thousands",
            "Thousands separator",
            Toggle::new(
                "appearance-thousands-toggle",
                appearance.thousands_separator,
            )
            .on_change(|on, _, cx| {
                update(cx, |settings| settings.appearance.thousands_separator = on);
            }),
        )
        .hint("Write counts as 12,480 instead of 12480")
        .keywords("number digits grouping comma count")
        .into(),
        Item::Section("Diffs"),
        Row::new(
            "appearance-diff-layout",
            "Layout",
            Segmented::new("appearance-diff-layout-mode")
                .segment("Unified")
                .segment("Split")
                .selected(usize::from(diff.view == DiffView::Split))
                .on_select(|index, _, cx| {
                    let view = if index == 1 {
                        DiffView::Split
                    } else {
                        DiffView::Unified
                    };
                    update(cx, |settings| settings.diff.view = view);
                }),
        )
        .hint("Split shows the old and new file side by side")
        .keywords("diff unified split side by side")
        .into(),
        Row::new(
            "appearance-colorblind",
            "Colour-blind friendly diffs",
            Toggle::new("appearance-colorblind-toggle", appearance.colorblind_diffs).on_change(
                |on, _, cx| update(cx, |settings| settings.appearance.colorblind_diffs = on),
            ),
        )
        .hint("Blue and orange instead of green and red")
        .keywords("color colour blind accessibility deuteranopia")
        .into(),
        Row::new(
            "appearance-intraline",
            "Word-level highlights",
            Toggle::new("appearance-intraline-toggle", diff.intraline)
                .on_change(|on, _, cx| update(cx, |settings| settings.diff.intraline = on)),
        )
        .hint("Mark the changed part of each line")
        .keywords("intraline word diff highlight")
        .into(),
        Row::new(
            "appearance-wrap",
            "Wrap long lines",
            Toggle::new("appearance-wrap-toggle", diff.wrap)
                .on_change(|on, _, cx| update(cx, |settings| settings.diff.wrap = on)),
        )
        .keywords("soft wrap diff")
        .into(),
        Row::new(
            "appearance-whitespace",
            "Hide whitespace changes",
            Toggle::new("appearance-whitespace-toggle", diff.hide_whitespace)
                .on_change(|on, _, cx| update(cx, |settings| settings.diff.hide_whitespace = on)),
        )
        .hint("Lines that differ only in spaces are not marked")
        .keywords("whitespace ignore space diff")
        .into(),
        Row::new(
            "appearance-tab-width",
            "Tab width",
            Stepper::new("tab-width", diff.tab_width.to_string(), |step, _, cx| {
                update(cx, |settings| {
                    settings.diff.tab_width = settings.diff.tab_width.saturating_add_signed(step);
                });
            })
            .limits(
                diff.tab_width > *tab_range.start(),
                diff.tab_width < *tab_range.end(),
            ),
        )
        .hint("Columns a tab character takes in diffs")
        .keywords("tab indent spaces")
        .into(),
    ]
}

/// −1.0 or +1.0 for a stepper's step.
fn direction(step: i32) -> f32 {
    if step < 0 { -1.0 } else { 1.0 }
}

/// A size as the stepper shows it: "13", "12.5".
fn size_label(size: f32) -> SharedString {
    let text = format!("{size:.1}");
    text.strip_suffix(".0").unwrap_or(&text).to_owned().into()
}

/// A text field sized like the other controls.
pub(crate) fn text_field(input: &Entity<TextInput>) -> AnyElement {
    div()
        .w(metrics::SETTINGS_CONTROL_WIDTH)
        .child(input.clone())
        .into_any_element()
}

/// A font picker with its size stepper.
fn font_control(picker: &Entity<FontPicker>, stepper: Stepper) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap_6()
        .child(picker.clone())
        .child(stepper)
        .into_any_element()
}

/// The three theme thumbnails: Match desktop, Light, Dark, each drawn in the
/// colour theme picked for its appearance.
fn theme_choices(appearance: &AppearanceSettings, cx: &App) -> AnyElement {
    let current = appearance.theme;
    let theme = cx.theme();
    let colors = theme.colors;
    let typography = theme.typography.clone();
    let light = super::theme_picker::picked_colors(appearance, Appearance::Light);
    let dark = super::theme_picker::picked_colors(appearance, Appearance::Dark);
    let choices = [
        (ThemeSetting::System, "Match desktop"),
        (ThemeSetting::Light, "Light"),
        (ThemeSetting::Dark, "Dark"),
    ];
    div()
        .flex()
        .gap_4()
        .pb_2()
        .children(choices.into_iter().map(|(setting, label)| {
            let selected = setting == current;
            let preview = match setting {
                ThemeSetting::System => div()
                    .flex()
                    .size_full()
                    .child(thumbnail(dark).w_1_2().overflow_hidden())
                    // The light half keeps its desk around the sheet's edge, so it shows on a
                    // page drawn in that same light theme.
                    .child(
                        div().w_1_2().h_full().flex().bg(light.bg_app).child(
                            div()
                                .flex_1()
                                .my_1()
                                .mr_1()
                                .rounded(metrics::RADIUS_SM)
                                .bg(light.bg_panel),
                        ),
                    ),
                ThemeSetting::Light => thumbnail(light),
                ThemeSetting::Dark => thumbnail(dark),
            };
            div()
                .id(SharedString::from(format!("theme-{label}")))
                .debug_selector(move || format!("theme-{label}"))
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    update(cx, |settings| settings.appearance.theme = setting);
                })
                .child(
                    div()
                        .w(metrics::THEME_THUMBNAIL_WIDTH)
                        .h(metrics::THEME_THUMBNAIL_HEIGHT)
                        .rounded(metrics::RADIUS_LG)
                        .overflow_hidden()
                        .border(metrics::FOCUS_RING_WIDTH)
                        // The accent ring marks the chosen theme, as on the accent swatches;
                        // the others need no outline, their desk colour sets them off.
                        .border_color(if selected {
                            colors.accent_focus
                        } else {
                            gpui::transparent_black()
                        })
                        .child(preview),
                )
                .child(
                    div()
                        .type_style(typography.sm())
                        .text_color(if selected {
                            colors.text_primary
                        } else {
                            colors.text_secondary
                        })
                        .child(label),
                )
        }))
        .into_any_element()
}

/// A miniature window in `colors`: the desk with a sidebar and a sheet.
fn thumbnail(colors: &Colors) -> gpui::Div {
    div()
        .flex()
        .size_full()
        .bg(colors.bg_app)
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .pt_2()
                .px_1()
                .w(metrics::THEME_THUMBNAIL_SIDEBAR)
                .h_full()
                .child(div().h_0p5().w_full().bg(colors.border_strong))
                .child(div().h_0p5().w_3_4().bg(colors.border_default)),
        )
        .child(
            div()
                .flex_1()
                .my_1()
                .mr_1()
                .rounded(metrics::RADIUS_SM)
                .bg(colors.bg_panel),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_drop_a_trailing_zero() {
        assert_eq!(size_label(13.0), "13");
        assert_eq!(size_label(12.5), "12.5");
    }

    #[test]
    fn fetch_labels_read_naturally() {
        assert_eq!(fetch_label(0), "Off");
        assert_eq!(fetch_label(1), "Every minute");
        assert_eq!(fetch_label(10), "Every 10 minutes");
        assert_eq!(fetch_label(60), "Every hour");
    }

    #[test]
    fn pages_have_distinct_ids() {
        let ids: std::collections::HashSet<_> = Page::ALL.iter().map(|page| page.id()).collect();
        assert_eq!(ids.len(), Page::ALL.len());
    }
}
