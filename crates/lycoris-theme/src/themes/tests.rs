//! Every theme against the accessibility floors, the named themes against their sources, and
//! the registry.

use std::fmt::Write as _;

use gpui::Hsla;

use super::derive::{self, over};
use super::*;
use crate::colors::{contrast_ratio, hex};
use crate::{Accent, AccentColor, Theme};

/// Collects every pair below its floor, so one run names all of them.
struct Floors {
    failures: Vec<String>,
}

impl Floors {
    fn check(
        &mut self,
        theme: &str,
        what: &str,
        fg: Hsla,
        backgrounds: &[(&str, Hsla)],
        floor: f32,
    ) {
        for (name, background) in backgrounds {
            let ratio = contrast_ratio(fg, *background);
            if ratio < floor {
                self.failures.push(format!(
                    "{theme}: {what} on {name} is {ratio:.2}, needs {floor}"
                ));
            }
        }
    }
}

/// Every theme, in both diff palettes: (label, colours).
fn every_theme() -> Vec<(String, Colors)> {
    ThemeId::ALL
        .iter()
        .flat_map(|id| {
            [
                (id.key_name(), *id.colors()),
                (
                    format!("{} (colour-blind)", id.key_name()),
                    *id.colorblind_colors(),
                ),
            ]
        })
        .collect()
}

impl ThemeId {
    /// "Lycoris" alone is ambiguous in messages; name its appearance.
    fn key_name(self) -> String {
        format!("{} {:?}", self.name(), self.appearance())
    }
}

/// WCAG AA for every theme: body text 4.5:1 on every surface and fill it is drawn on,
/// secondary and tertiary text 4.5:1 where rows draw them (more than AA's 3:1 for
/// large text), diff text 4.5:1 on every diff fill, syntax 4.5:1 on code surfaces and 3.5:1
/// on highlights, and 3:1 for focus rings, control outlines, graph lanes and the check
/// glyph. Fills must stand off their surface (fills, not strokes).
#[test]
fn every_theme_meets_the_contrast_floors() {
    let mut floors = Floors {
        failures: Vec::new(),
    };
    for (theme, c) in every_theme() {
        let t = theme.as_str();
        let surfaces = [
            ("desk", c.bg_app),
            ("sheet", c.bg_panel),
            ("raised", c.bg_raised),
            ("inset", c.bg_inset),
            ("card", c.bg_card),
        ];
        let fields = [
            ("field", c.bg_field),
            ("desk field", c.bg_field_app),
            ("raised field", c.bg_field_raised),
        ];
        let row_fills = [
            ("desk hover", c.hover_app),
            ("sheet hover", c.hover_panel),
            ("raised hover", c.hover_raised),
            ("desk selection", c.sel_app),
            ("sheet selection", c.sel_panel),
            ("focused selection", c.accent_subtle),
            ("menu highlight", c.accent_subtle_raised),
        ];
        let diff_fills = [
            ("added line", c.diff_add_bg),
            ("added gutter", c.diff_add_gutter),
            ("added word", c.diff_add_word),
            ("removed line", c.diff_del_bg),
            ("removed gutter", c.diff_del_gutter),
            ("removed word", c.diff_del_word),
        ];
        let all = |groups: &[&[(&'static str, Hsla)]]| -> Vec<(&'static str, Hsla)> {
            groups
                .iter()
                .flat_map(|group| group.iter().copied())
                .collect()
        };

        // Body text.
        let body = all(&[&surfaces, &fields, &row_fills, &diff_fills]);
        floors.check(t, "text.primary", c.text_primary, &body, 4.5);
        floors.check(
            t,
            "text.primary",
            c.text_primary,
            &[("text selection", c.text_selection)],
            3.5,
        );
        // Secondary text: metadata on rows, selected rows, chips and diff gutters.
        let chips: Vec<(&str, Hsla)> = surfaces[..3]
            .iter()
            .chain(&row_fills[5..6])
            .map(|(name, fill)| (*name, over(c.chip_fill, *fill)))
            .collect();
        floors.check(
            t,
            "text.secondary",
            c.text_secondary,
            &all(&[&surfaces, &row_fills]),
            4.5,
        );
        // The tiers stay in order of prominence on the sheet.
        let on_sheet = |color: Hsla| contrast_ratio(color, c.bg_panel);
        if on_sheet(c.text_secondary) > on_sheet(c.text_primary) + 0.01
            || on_sheet(c.text_tertiary) > on_sheet(c.text_secondary) + 0.01
        {
            floors
                .failures
                .push(format!("{t}: text tiers out of order"));
        }
        floors.check(t, "text.secondary (chip)", c.text_secondary, &chips, 4.5);
        floors.check(
            t,
            "line number",
            c.text_secondary,
            &[diff_fills[1], diff_fills[4]],
            4.5,
        );
        // Tertiary text: placeholders and timestamps on resting surfaces.
        floors.check(
            t,
            "text.tertiary",
            c.text_tertiary,
            &all(&[&surfaces[..3], &surfaces[4..], &fields, &row_fills[1..2]]),
            4.5,
        );
        floors.check(
            t,
            "text.disabled",
            c.text_disabled,
            &all(&[&surfaces[..3], &fields]),
            2.0,
        );
        // Diff text: default code text on every diff fill.
        floors.check(t, "syn.text", c.syn_text, &diff_fills, 4.5);
        floors.check(
            t,
            "hunk header",
            c.diff_hunk_text,
            &[("hunk", c.diff_hunk_bg)],
            4.5,
        );
        // Syntax.
        let code = [("sheet", c.bg_panel), ("inset", c.bg_inset)];
        let highlights = [
            diff_fills[0],
            diff_fills[3],
            diff_fills[2],
            diff_fills[5],
            ("find match", c.find_match),
            ("current find match", c.find_match_current),
        ];
        for (name, color) in [
            ("syn.text", c.syn_text),
            ("syn.keyword", c.syn_keyword),
            ("syn.function", c.syn_function),
            ("syn.type", c.syn_type),
            ("syn.string", c.syn_string),
            ("syn.number", c.syn_number),
            ("syn.constant", c.syn_constant),
            ("syn.property", c.syn_property),
            ("syn.punct", c.syn_punct),
            ("syn.comment", c.syn_comment),
            ("syn.tag", c.syn_tag),
            ("syn.heading", c.syn_heading),
        ] {
            floors.check(t, name, color, &code, 4.5);
            floors.check(t, name, color, &highlights, 3.5);
        }
        // Accent and states.
        floors.check(t, "accent.text", c.accent_text, &surfaces[..3], 4.5);
        for (name, solid, subtle) in [
            ("success", c.success, c.success_subtle),
            ("danger", c.danger, c.danger_subtle),
            ("warning", c.warning, c.warning_subtle),
            ("merged", c.state_merged, c.merged_subtle),
        ] {
            floors.check(
                t,
                name,
                solid,
                &[("sheet", c.bg_panel), ("its chip", subtle)],
                4.5,
            );
        }
        for (name, fill) in [
            ("primary", c.primary_bg),
            ("primary hover", c.primary_hover),
            ("primary pressed", c.primary_pressed),
        ] {
            floors.check(t, "primary.text", c.primary_text, &[(name, fill)], 4.5);
        }
        // Marks.
        floors.check(
            t,
            "focus ring",
            c.accent_focus,
            &all(&[&surfaces[..3], &fields[..1]]),
            3.0,
        );
        floors.check(t, "checkbox fill", c.accent_solid, &surfaces[1..2], 3.0);
        floors.check(
            t,
            "check glyph",
            c.control_knob,
            &[("checkbox", c.accent_solid)],
            3.0,
        );
        floors.check(t, "control outline", c.control_border, &surfaces[1..2], 3.0);
        for lane in 0..6 {
            floors.check(t, "graph lane", c.graph_lane(lane), &surfaces[1..2], 3.0);
        }
        // Fills stand off their surface.
        for (name, fill, surface, step) in [
            ("desk under the sheet", c.bg_app, c.bg_panel, 1.06),
            ("field on the sheet", c.bg_field, c.bg_panel, 1.07),
            ("field on the desk", c.bg_field_app, c.bg_app, 1.07),
            ("field in a menu", c.bg_field_raised, c.bg_raised, 1.07),
            ("card on the sheet", c.bg_card, c.bg_panel, 1.04),
            ("field in a card", c.bg_field, c.bg_card, 1.04),
            ("selected segment", c.control_selected, c.bg_field, 1.1),
            ("text selection", c.text_selection, c.bg_panel, 1.15),
        ] {
            let ratio = contrast_ratio(fill, surface);
            if ratio < step {
                floors
                    .failures
                    .push(format!("{t}: {name} steps {ratio:.3}, needs {step}"));
            }
        }
        for ((name, chip), (_, surface)) in chips.iter().zip(&surfaces).take(3) {
            let ratio = contrast_ratio(*chip, *surface);
            if ratio < 1.05 {
                floors
                    .failures
                    .push(format!("{t}: chip on {name} steps {ratio:.3}, needs 1.05"));
            }
        }
    }
    floors.failures.retain(|failure| {
        !DESIGN_EXCEPTIONS
            .iter()
            .any(|known| failure.starts_with(known))
    });
    assert!(floors.failures.is_empty(), "{}", floors.failures.join("\n"));
}

/// Pairs of the design's own palette below a floor this test adds, left as the
/// design has them because the Lycoris themes are its token tables unchanged: the
/// colour-blind dark palette's added-word tint puts the grey comment colour at
/// 3.35:1, under the 3.5:1 floor for highlights.
const DESIGN_EXCEPTIONS: &[&str] = &["Lycoris Dark (colour-blind): syn.comment on added word"];

/// `0xrrggbb` of an opaque colour, for messages.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the channel is rounded and clamped to 0..=255 first"
)]
fn hex_of(color: Hsla) -> String {
    let c = gpui::Rgba::from(color);
    let byte = |v: f32| (v * 255.).round().clamp(0., 255.) as u8;
    format!("#{:02x}{:02x}{:02x}", byte(c.r), byte(c.g), byte(c.b))
}

/// The palette values each named theme had to move to reach a floor: the adjustment notes
/// that document each change. A change here means a palette or the derivation changed what users
/// see; update it with `UPDATE_EXPECT=1` and say why in review.
#[test]
fn adjustments_are_the_documented_ones() {
    let mut report = String::new();
    for id in ThemeId::ALL {
        let Some(palette) = id.palette() else {
            continue;
        };
        for (diffs, label) in [
            (Diffs::RedGreen, ""),
            (Diffs::BlueOrange, " (colour-blind only)"),
        ] {
            let derived = derive::colors(palette, diffs);
            for adjustment in derived.adjustments {
                let line = format!(
                    "{}: {} {} -> {}{label}",
                    id.name(),
                    adjustment.token,
                    hex_of(adjustment.from),
                    hex_of(adjustment.to)
                );
                // The colour-blind palette repeats every adjustment the normal one makes.
                if !report.contains(&line.replace(label, "")) {
                    writeln!(report, "{line}").unwrap();
                }
            }
        }
    }
    expect_test::expect![[r"
        GitHub Dark: text_secondary #7d8590 -> #959ba4
        GitHub Dark: text_tertiary #6e7681 -> #808893
        One Dark: text_secondary #7f848e -> #a8abb2
        One Dark: text_tertiary #636b78 -> #979ea9
        One Dark: danger #e06c75 -> #e5848b
        One Dark: state_merged #c678dd -> #cc86e1
        One Dark: syn_keyword #c678dd -> #d191e3
        One Dark: syn_number #d19a66 -> #d39e6c
        One Dark: syn_constant #d19a66 -> #d39e6c
        One Dark: syn_property #e06c75 -> #e89097
        One Dark: syn_comment #7f848e -> #a5a9b0
        One Dark: syn_tag #e06c75 -> #e89097
        One Dark: syn_heading #e06c75 -> #e89097
        Catppuccin Mocha: text_secondary #a6adc8 -> #b1b8cf
        Catppuccin Mocha: text_tertiary #7f849c -> #969aae
        Catppuccin Mocha: syn_punct #9399b2 -> #a8adc1
        Catppuccin Mocha: syn_comment #9399b2 -> #a8adc1
        Catppuccin Mocha: syn_heading #f38ba8 -> #f490ac
        Gruvbox Dark: text_secondary #a89984 -> #c4baac
        Gruvbox Dark: text_tertiary #928374 -> #ab9f94
        Gruvbox Dark: accent_text #83a598 -> #88a89c
        Gruvbox Dark: danger #fb4934 -> #fc7a6b
        Gruvbox Dark: state_merged #d3869b -> #d58da1
        Gruvbox Dark: syn_keyword #fb4934 -> #fc8c7e
        Gruvbox Dark: syn_number #d3869b -> #da9aab
        Gruvbox Dark: syn_constant #d3869b -> #da9aab
        Gruvbox Dark: syn_property #689d6a -> #8eb58f
        Gruvbox Dark: syn_punct #a89984 -> #b6aa98
        Gruvbox Dark: syn_comment #928374 -> #b4aaa0
        Gruvbox Dark: syn_heading #458588 -> #76b6b9
        Gruvbox Dark: success (colour-blind) #83a598 -> #88a89c (colour-blind only)
        Solarized Dark: text_primary #839496 -> #9facae
        Solarized Dark: text_secondary #93a1a1 -> #9facac
        Solarized Dark: text_tertiary #586e75 -> #849ca3
        Solarized Dark: accent_text #268bd2 -> #3d9adc
        Solarized Dark: success #859900 -> #869a00
        Solarized Dark: danger #dc322f -> #e66a68
        Solarized Dark: warning #b58900 -> #b68a00
        Solarized Dark: state_merged #6c71c4 -> #878bcf
        Solarized Dark: syn_text #839496 -> #92a1a3
        Solarized Dark: syn_keyword #859900 -> #8ba000
        Solarized Dark: syn_function #268bd2 -> #439edd
        Solarized Dark: syn_type #cb4b16 -> #eb7544
        Solarized Dark: syn_string #2aa198 -> #2ca79e
        Solarized Dark: syn_number #d33682 -> #e072a7
        Solarized Dark: syn_constant #b58900 -> #be9000
        Solarized Dark: syn_property #268bd2 -> #439edd
        Solarized Dark: syn_punct #839496 -> #899a9b
        Solarized Dark: syn_comment #586e75 -> #839aa2
        Solarized Dark: syn_tag #268bd2 -> #439edd
        Solarized Dark: syn_heading #268bd2 -> #439edd
        Solarized Dark: success (colour-blind) #268bd2 -> #3797db (colour-blind only)
        Solarized Dark: danger (colour-blind) #cb4b16 -> #e96b37 (colour-blind only)
        Ayu Mirage: text_secondary #9a9a98 -> #c0c0bf
        Ayu Mirage: text_tertiary #7b7d7f -> #adafb0
        Ayu Mirage: danger #f18779 -> #f18a7d
        Ayu Mirage: syn_comment #5c6773 -> #abb3bc
        Tokyo Night: bg_app #16161e -> #15151e
        Tokyo Night: text_secondary #787c99 -> #9699af
        Tokyo Night: text_tertiary #515670 -> #878ca8
        Tokyo Night: accent_text #6183bb -> #6a8abf
        Tokyo Night: syn_comment #51597d -> #959cba
        Rosé Pine: text_secondary #908caa -> #a7a4bb
        Rosé Pine: text_tertiary #6e6a86 -> #928ea6
        Rosé Pine: syn_keyword #31748f -> #59a7c6
        Rosé Pine: syn_punct #908caa -> #9e9ab5
        Rosé Pine: syn_comment #6e6a86 -> #9e9bb0
        Rosé Pine: success (colour-blind) #31748f -> #489ec0 (colour-blind only)
        Night Owl: bg_app #011627 -> #010e1a
        Night Owl: text_tertiary #4b6479 -> #6e8ca5
        Night Owl: danger #ef5350 -> #f16361
        Night Owl: syn_constant #ff5874 -> #ff6e86
        Night Owl: syn_comment #637777 -> #8fa2a2
        Kanagawa Wave: text_secondary #938aa9 -> #a9a1ba
        Kanagawa Wave: text_tertiary #54546d -> #8f8fa9
        Kanagawa Wave: success #76946a -> #85a07a
        Kanagawa Wave: danger #c34043 -> #d78082
        Kanagawa Wave: state_merged #957fb8 -> #a390c1
        Kanagawa Wave: syn_keyword #957fb8 -> #a896c5
        Kanagawa Wave: syn_function #7e9cd8 -> #809ed9
        Kanagawa Wave: syn_number #d27e99 -> #d587a0
        Kanagawa Wave: syn_comment #727169 -> #9f9e97
        Kanagawa Wave: syn_heading #7e9cd8 -> #809ed9
        Everforest Dark: text_secondary #9da9a0 -> #b2bcb5
        Everforest Dark: text_tertiary #7a8478 -> #a2a9a0
        Everforest Dark: danger #e67e80 -> #eb989a
        Everforest Dark: state_merged #d699b6 -> #d89eb9
        Everforest Dark: syn_keyword #e67e80 -> #ec9fa1
        Everforest Dark: syn_string #83c092 -> #85c194
        Everforest Dark: syn_number #d699b6 -> #dba4be
        Everforest Dark: syn_constant #d699b6 -> #dba4be
        Everforest Dark: syn_property #7fbbb3 -> #85beb7
        Everforest Dark: syn_punct #859289 -> #adb6b0
        Everforest Dark: syn_comment #859289 -> #adb6b0
        Everforest Dark: syn_tag #e69875 -> #e9a484
        Everforest Dark: syn_heading #e67e80 -> #ec9fa1
        Everforest Dark: danger (colour-blind) #e69875 -> #e79d7b (colour-blind only)
        Flexoki Dark: text_secondary #878580 -> #a09e9a
        Flexoki Dark: text_tertiary #575653 -> #8f8e8a
        Flexoki Dark: danger #d14d41 -> #d66156
        Flexoki Dark: syn_number #8b7ec8 -> #8e81c9
        Flexoki Dark: syn_property #4385be -> #5390c4
        Flexoki Dark: syn_punct #878580 -> #8c8b86
        Flexoki Dark: syn_comment #878580 -> #8c8b86
        Flexoki Dark: syn_tag #4385be -> #5390c4
        Flexoki Dark: syn_heading #ce5d97 -> #d1679d
        Flexoki Dark: success (colour-blind) #4385be -> #4b8ac1 (colour-blind only)
        Tomorrow Night: bg_app #1d1f21 -> #181a1b
        Tomorrow Night: text_secondary #969896 -> #acaeac
        Tomorrow Night: text_tertiary #373b41 -> #8f96a0
        Tomorrow Night: danger #cc6666 -> #d58080
        Tomorrow Night: syn_keyword #b294bb -> #b79bc0
        Tomorrow Night: syn_function #81a2be -> #89a8c2
        Tomorrow Night: syn_number #de935f -> #de9360
        Tomorrow Night: syn_constant #de935f -> #de9360
        Tomorrow Night: syn_property #cc6666 -> #da9191
        Tomorrow Night: syn_comment #969896 -> #a3a5a3
        Tomorrow Night: syn_tag #cc6666 -> #da9191
        Vitesse Dark: bg_app #121212 -> #090909
        Vitesse Dark: text_secondary #858480 -> #9b9b97
        Vitesse Dark: text_tertiary #52514f -> #888683
        Vitesse Dark: success #4d9375 -> #4f9778
        Vitesse Dark: syn_keyword #4d9375 -> #59a886
        Vitesse Dark: syn_number #4c9a91 -> #52a79d
        Vitesse Dark: syn_constant #4d9375 -> #59a886
        Vitesse Dark: syn_punct #666666 -> #999999
        Vitesse Dark: syn_comment #687668 -> #8f9d8f
        Vitesse Dark: syn_tag #4d9375 -> #59a886
        Vitesse Dark: syn_heading #4d9375 -> #59a886
        Iceberg Dark: text_secondary #6b7089 -> #a1a4b5
        Iceberg Dark: text_tertiary #444b71 -> #848bb5
        Iceberg Dark: syn_comment #6b7089 -> #9498ac
        Nightfox: text_secondary #aeafb0 -> #b2b3b4
        Nightfox: text_tertiary #71839b -> #97a4b6
        Nightfox: danger #c94f6d -> #dc8ca0
        Nightfox: state_merged #9d79d6 -> #b296df
        Nightfox: syn_keyword #9d79d6 -> #b397df
        Nightfox: syn_property #719cd6 -> #80a7da
        Nightfox: syn_comment #738091 -> #9ca5b1
        Nightfox: syn_tag #9d79d6 -> #b397df
        Nightfox: success (colour-blind) #719cd6 -> #7ea5da (colour-blind only)
        Horizon Dark: bg_app #1c1e26 -> #17191f
        Horizon Dark: text_secondary #9ea1a4 -> #a6a9ab
        Horizon Dark: text_tertiary #797b80 -> #8f9195
        Horizon Dark: accent_text #e95378 -> #ea597d
        Horizon Dark: danger #f43e5c -> #f6677f
        Horizon Dark: state_merged #b877db -> #bc7edd
        Horizon Dark: syn_keyword #a96ec9 -> #bd90d6
        Horizon Dark: syn_function #24a2ad -> #27b1bd
        Horizon Dark: syn_number #db887a -> #dc8c7e
        Horizon Dark: syn_constant #db887a -> #dc8c7e
        Horizon Dark: syn_property #d55170 -> #e2869b
        Horizon Dark: syn_comment #4c4d53 -> #9fa0a7
        Horizon Dark: syn_tag #d55170 -> #e2869b
        Horizon Dark: syn_heading #d55170 -> #e2869b
        Nord: bg_app #2e3440 -> #2a303b
        Nord: text_secondary #c7cdd8 -> #cbd0da
        Nord: text_tertiary #4c566a -> #a5aebf
        Nord: danger #bf616a -> #d9a1a6
        Nord: state_merged #b48ead -> #c4a6bf
        Nord: syn_keyword #81a1c1 -> #a7bed4
        Nord: syn_function #88c0d0 -> #8ec3d2
        Nord: syn_type #8fbcbb -> #9ac3c2
        Nord: syn_string #a3be8c -> #aac394
        Nord: syn_number #b48ead -> #cdb4c8
        Nord: syn_constant #81a1c1 -> #a7bed4
        Nord: syn_comment #616e88 -> #b4bbca
        Nord: syn_tag #81a1c1 -> #a7bed4
        Nord: syn_heading #88c0d0 -> #8ec3d2
        Nord: success (colour-blind) #81a1c1 -> #98b2cc (colour-blind only)
        Nord: danger (colour-blind) #d08770 -> #dba290 (colour-blind only)
        GitHub Dark Dimmed: text_secondary #768390 -> #a1aab3
        GitHub Dark Dimmed: text_tertiary #636e7b -> #97a0ab
        GitHub Dark Dimmed: accent_solid #316dca -> #3f78d0
        GitHub Dark Dimmed: accent_focus #316dca -> #427ad1
        GitHub Dark Dimmed: accent_text #539bf5 -> #549cf5
        GitHub Dark Dimmed: success #57ab5a -> #5bad5e
        GitHub Dark Dimmed: danger #e5534b -> #eb7a74
        GitHub Dark Dimmed: warning #c69026 -> #c89226
        GitHub Dark Dimmed: state_merged #b083f0 -> #b286f0
        GitHub Dark Dimmed: syn_keyword #f47067 -> #f57b73
        GitHub Dark Dimmed: syn_comment #768390 -> #97a1ab
        GitHub Dark Dimmed: success (colour-blind) #539bf5 -> #579df5 (colour-blind only)
        GitHub Dark Dimmed: danger (colour-blind) #cc6b2c -> #da8752 (colour-blind only)
        Dracula: text_secondary #6272a4 -> #bdc3d9
        Dracula: text_tertiary #6272a4 -> #9ba5c5
        Dracula: danger #ff5555 -> #ff8787
        Dracula: state_merged #bd93f9 -> #c097f9
        Dracula: syn_keyword #ff79c6 -> #ffa1d7
        Dracula: syn_number #bd93f9 -> #cfb1fb
        Dracula: syn_constant #bd93f9 -> #cfb1fb
        Dracula: syn_comment #6272a4 -> #b7bed5
        Dracula: syn_tag #ff79c6 -> #ffa1d7
        Dracula: syn_heading #bd93f9 -> #cfb1fb
        GitHub Light: text_secondary #656d76 -> #5d646d
        GitHub Light: text_tertiary #8c959f -> #636c77
        GitHub Light: success #1a7f37 -> #197c36
        GitHub Light: warning #9a6700 -> #936200
        GitHub Light: state_merged #8250df -> #7f4cde
        GitHub Light: syn_keyword #cf222e -> #bf1f2a
        GitHub Light: syn_function #8250df -> #753ddc
        GitHub Light: syn_comment #6e7781 -> #5c636b
        GitHub Light: success (colour-blind) #0969da -> #0968d8 (colour-blind only)
        GitHub Light: danger (colour-blind) #bc4c00 -> #b74a00 (colour-blind only)
        One Light: text_tertiary #7e8086 -> #64666b
        One Light: accent_text #5b79e3 -> #3c60de
        One Light: success #669f59 -> #4b7541
        One Light: danger #d36151 -> #bc412f
        One Light: warning #a48819 -> #7e6913
        One Light: state_merged #a449ab -> #9f47a6
        One Light: syn_keyword #a449ab -> #9a45a1
        One Light: syn_function #5b79e3 -> #385cdd
        One Light: syn_type #3882b7 -> #2f6c99
        One Light: syn_string #649f57 -> #48723e
        One Light: syn_number #ad6e25 -> #905c1f
        One Light: syn_constant #c18401 -> #8b5f01
        One Light: syn_property #d3604f -> #b63f2d
        One Light: syn_comment #a2a3a7 -> #66676c
        One Light: syn_tag #5c78e2 -> #3a5cdc
        One Light: syn_heading #d3604f -> #b63f2d
        One Light: success (colour-blind) #5c78e2 -> #3f60dd (colour-blind only)
        One Light: danger (colour-blind) #ad6e25 -> #955f20 (colour-blind only)
        Catppuccin Latte: text_secondary #6c6f85 -> #5a5c6f
        Catppuccin Latte: text_tertiary #8c8fa1 -> #636679
        Catppuccin Latte: accent_text #1e66f5 -> #0c5af4
        Catppuccin Latte: success #40a02b -> #2d711e
        Catppuccin Latte: danger #d20f39 -> #c50e36
        Catppuccin Latte: warning #df8e1d -> #8a5812
        Catppuccin Latte: state_merged #8839ef -> #802bee
        Catppuccin Latte: syn_keyword #8839ef -> #8330ee
        Catppuccin Latte: syn_function #1e66f5 -> #0b57ef
        Catppuccin Latte: syn_type #df8e1d -> #8e5a12
        Catppuccin Latte: syn_string #40a02b -> #2e741f
        Catppuccin Latte: syn_number #fe640b -> #b14101
        Catppuccin Latte: syn_constant #fe640b -> #b14101
        Catppuccin Latte: syn_property #1e66f5 -> #0b57ef
        Catppuccin Latte: syn_punct #7c7f93 -> #626477
        Catppuccin Latte: syn_comment #7c7f93 -> #626477
        Catppuccin Latte: syn_tag #1e66f5 -> #0b57ef
        Catppuccin Latte: syn_heading #d20f39 -> #ca0e37
        Catppuccin Latte: graph_lane_2 #ea76cb -> #e450bd
        Catppuccin Latte: graph_lane_3 #40a02b -> #3f9f2b
        Catppuccin Latte: graph_lane_4 #fe640b -> #f25901
        Catppuccin Latte: success (colour-blind) #1e66f5 -> #0a55e9 (colour-blind only)
        Catppuccin Latte: danger (colour-blind) #fe640b -> #ad4001 (colour-blind only)
        Gruvbox Light: text_secondary #7c6f64 -> #655a51
        Gruvbox Light: text_tertiary #928374 -> #716559
        Gruvbox Light: success #79740e -> #68640c
        Gruvbox Light: warning #b57614 -> #86580f
        Gruvbox Light: syn_function #b57614 -> #87580f
        Gruvbox Light: syn_type #b57614 -> #87580f
        Gruvbox Light: syn_string #79740e -> #68640c
        Gruvbox Light: syn_property #689d6a -> #456a46
        Gruvbox Light: syn_punct #7c6f64 -> #6b6056
        Gruvbox Light: syn_comment #928374 -> #6b6054
        Gruvbox Light: syn_tag #427b58 -> #3a6c4d
        Gruvbox Light: syn_heading #458588 -> #376a6c
        Gruvbox Light: danger (colour-blind) #af3a03 -> #ae3a03 (colour-blind only)
        Solarized Light: text_primary #657b83 -> #516369
        Solarized Light: syn_text #657b83 -> #53656c
        Solarized Light: text_secondary #586e75 -> #50646a
        Solarized Light: text_selection #eee8d5 -> #e2e9e1
        Solarized Light: text_tertiary #93a1a1 -> #5a6767
        Solarized Light: accent_text #268bd2 -> #1e6da5
        Solarized Light: success #859900 -> #617000
        Solarized Light: danger #dc322f -> #ca2522
        Solarized Light: warning #b58900 -> #846400
        Solarized Light: state_merged #6c71c4 -> #5a5fbd
        Solarized Light: syn_keyword #859900 -> #657400
        Solarized Light: syn_function #268bd2 -> #1f72ac
        Solarized Light: syn_type #cb4b16 -> #bd4615
        Solarized Light: syn_string #2aa198 -> #207973
        Solarized Light: syn_number #d33682 -> #c72c77
        Solarized Light: syn_constant #b58900 -> #8a6800
        Solarized Light: syn_property #268bd2 -> #1f72ac
        Solarized Light: syn_punct #657b83 -> #5c7078
        Solarized Light: syn_comment #93a1a1 -> #617070
        Solarized Light: syn_tag #268bd2 -> #1f72ac
        Solarized Light: syn_heading #268bd2 -> #1f72ac
        Solarized Light: graph_lane_3 #859900 -> #849800
        Solarized Light: graph_lane_4 #b58900 -> #b48800
        Solarized Light: graph_lane_6 #2aa198 -> #299f96
        Solarized Light: success (colour-blind) #268bd2 -> #1e6da5 (colour-blind only)
        Solarized Light: danger (colour-blind) #cb4b16 -> #b64314 (colour-blind only)
        Ayu Light: text_secondary #8b8e92 -> #616367
        Ayu Light: text_tertiary #a9acae -> #64676a
        Ayu Light: accent_solid #3b9ee5 -> #1f90e1
        Ayu Light: accent_focus #3b9ee5 -> #1d8dde
        Ayu Light: accent_text #f98d3f -> #b14e06
        Ayu Light: success #85b304 -> #577503
        Ayu Light: danger #ef7271 -> #d41918
        Ayu Light: warning #f1ad49 -> #975f0c
        Ayu Light: state_merged #a37acc -> #8752bc
        Ayu Light: syn_keyword #fa8d3e -> #b74f05
        Ayu Light: syn_function #f2ad48 -> #9c610b
        Ayu Light: syn_type #389ee6 -> #1773b4
        Ayu Light: syn_string #86b300 -> #5a7800
        Ayu Light: syn_number #a37acc -> #8a55be
        Ayu Light: syn_constant #a37acc -> #8a55be
        Ayu Light: syn_property #3b9ee5 -> #1873b4
        Ayu Light: syn_punct #73777b -> #6b6f72
        Ayu Light: syn_comment #abb0b6 -> #686f78
        Ayu Light: syn_tag #3b9ee5 -> #1873b4
        Ayu Light: graph_lane_1 #3b9ee5 -> #3199e4
        Ayu Light: graph_lane_2 #ef7271 -> #ee6867
        Ayu Light: graph_lane_3 #85b304 -> #77a004
        Ayu Light: graph_lane_4 #f1ad49 -> #cf8210
        Ayu Light: graph_lane_6 #4dbf99 -> #3ba481
        Ayu Light: success (colour-blind) #3b9ee5 -> #1770af (colour-blind only)
        Ayu Light: danger (colour-blind) #fa8d3e -> #b24d05 (colour-blind only)
        Tokyo Night Light: text_selection #d7d9e1 -> #d3d9e6
        Tokyo Night Light: text_tertiary #707280 -> #585a65
        Tokyo Night Light: warning #8f5e15 -> #825613
        Tokyo Night Light: state_merged #7b43ba -> #7942b7
        Tokyo Night Light: syn_function #2959aa -> #2754a0
        Tokyo Night Light: syn_type #006c86 -> #005e75
        Tokyo Night Light: syn_number #965027 -> #834622
        Tokyo Night Light: syn_constant #965027 -> #834622
        Tokyo Night Light: syn_punct #006c86 -> #005e75
        Tokyo Night Light: syn_comment #888b94 -> #53565d
        Tokyo Night Light: syn_tag #8c4351 -> #86404d
        Tokyo Night Light: danger (colour-blind) #965027 -> #904d26 (colour-blind only)
        Rosé Pine Dawn: bg_app #fffaf3 -> #f3ede8
        Rosé Pine Dawn: text_secondary #797593 -> #65617c
        Rosé Pine Dawn: text_selection #efe9e5 -> #f4e2db
        Rosé Pine Dawn: text_tertiary #9893a5 -> #6c677b
        Rosé Pine Dawn: accent_solid #d7827e -> #ce6763
        Rosé Pine Dawn: accent_focus #d7827e -> #ce6763
        Rosé Pine Dawn: accent_text #907aa9 -> #796095
        Rosé Pine Dawn: success #56949f -> #406e76
        Rosé Pine Dawn: danger #b4637a -> #a04d64
        Rosé Pine Dawn: warning #d7827e -> #b63e38
        Rosé Pine Dawn: state_merged #907aa9 -> #755d90
        Rosé Pine Dawn: syn_function #d7827e -> #b63e38
        Rosé Pine Dawn: syn_type #56949f -> #406e76
        Rosé Pine Dawn: syn_string #ea9d34 -> #925b0f
        Rosé Pine Dawn: syn_number #d7827e -> #b63e38
        Rosé Pine Dawn: syn_constant #d7827e -> #b63e38
        Rosé Pine Dawn: syn_property #56949f -> #406e76
        Rosé Pine Dawn: syn_punct #797593 -> #686480
        Rosé Pine Dawn: syn_comment #9893a5 -> #6a6479
        Rosé Pine Dawn: syn_tag #56949f -> #406e76
        Rosé Pine Dawn: syn_heading #56949f -> #406e76
        Rosé Pine Dawn: graph_lane_4 #ea9d34 -> #c97d15
        Rosé Pine Dawn: graph_lane_6 #d7827e -> #d2736e
        Rosé Pine Dawn: danger (colour-blind) #d7827e -> #b63e38 (colour-blind only)
        Light Owl: text_tertiary #90a7b2 -> #546d79
        Light Owl: accent_solid #2aa298 -> #289a90
        Light Owl: accent_focus #2aa298 -> #289a90
        Light Owl: accent_text #994cc3 -> #984ac2
        Light Owl: success #08916a -> #077a59
        Light Owl: danger #de3d3b -> #cf2523
        Light Owl: warning #e0af02 -> #846701
        Light Owl: state_merged #994cc3 -> #9646c1
        Light Owl: syn_keyword #994cc3 -> #9749c2
        Light Owl: syn_function #4876d6 -> #3568d2
        Light Owl: syn_string #c96765 -> #bc4442
        Light Owl: syn_constant #bc5454 -> #b74848
        Light Owl: syn_property #0c969b -> #0a797d
        Light Owl: syn_comment #989fb1 -> #646d84
        Light Owl: syn_tag #994cc3 -> #9749c2
        Light Owl: syn_heading #4876d6 -> #3568d2
        Light Owl: graph_lane_4 #e0af02 -> #b58d02
        Light Owl: success (colour-blind) #288ed7 -> #1f70a9 (colour-blind only)
        Light Owl: danger (colour-blind) #c96765 -> #b94341 (colour-blind only)
        Kanagawa Lotus: text_primary #545464 -> #4f4f5d
        Kanagawa Lotus: text_secondary #766b90 -> #544c66
        Kanagawa Lotus: text_tertiary #a09cac -> #595566
        Kanagawa Lotus: accent_text #6693bf -> #355a7f
        Kanagawa Lotus: success #6e915f -> #475e3d
        Kanagawa Lotus: danger #d7474b -> #a72428
        Kanagawa Lotus: warning #de9800 -> #765100
        Kanagawa Lotus: syn_function #4d699b -> #476190
        Kanagawa Lotus: syn_type #597b75 -> #4a6762
        Kanagawa Lotus: syn_string #6f894e -> #54673b
        Kanagawa Lotus: syn_number #b35b79 -> #984662
        Kanagawa Lotus: syn_constant #cc6d00 -> #944f00
        Kanagawa Lotus: syn_property #77713f -> #676237
        Kanagawa Lotus: syn_punct #4e8ca2 -> #396777
        Kanagawa Lotus: syn_comment #8a8980 -> #62615a
        Kanagawa Lotus: syn_tag #6693bf -> #3b648c
        Kanagawa Lotus: syn_heading #4d699b -> #476190
        Kanagawa Lotus: graph_lane_4 #de9800 -> #b57c00
        Kanagawa Lotus: success (colour-blind) #4d699b -> #405882 (colour-blind only)
        Kanagawa Lotus: danger (colour-blind) #cc6d00 -> #864800 (colour-blind only)
        Everforest Light: text_primary #5c6a72 -> #56636b
        Everforest Light: text_secondary #829181 -> #596558
        Everforest Light: text_selection #eaedc8 -> #e9e9c8
        Everforest Light: text_tertiary #a6b0a0 -> #5e6957
        Everforest Light: accent_solid #93b259 -> #759043
        Everforest Light: accent_focus #93b259 -> #759043
        Everforest Light: accent_text #3a94c5 -> #2c7196
        Everforest Light: success #8da101 -> #637101
        Everforest Light: danger #f85552 -> #d50c09
        Everforest Light: warning #dfa000 -> #8b6300
        Everforest Light: state_merged #df69ba -> #be288f
        Everforest Light: syn_keyword #f85552 -> #d60c09
        Everforest Light: syn_function #8da101 -> #637101
        Everforest Light: syn_type #dfa000 -> #8b6400
        Everforest Light: syn_string #35a77c -> #267859
        Everforest Light: syn_number #df69ba -> #be298f
        Everforest Light: syn_constant #df69ba -> #be298f
        Everforest Light: syn_property #3a94c5 -> #2c7196
        Everforest Light: syn_punct #939f91 -> #626e60
        Everforest Light: syn_comment #939f91 -> #626e60
        Everforest Light: syn_tag #f57d26 -> #af4e08
        Everforest Light: syn_heading #f85552 -> #d60c09
        Everforest Light: syn_text #5c6a72 -> #5a676f
        Everforest Light: graph_lane_3 #8da101 -> #859801
        Everforest Light: graph_lane_4 #dfa000 -> #ba8600
        Everforest Light: graph_lane_5 #df69ba -> #dd61b6
        Everforest Light: graph_lane_6 #35a77c -> #33a177
        Everforest Light: success (colour-blind) #3a94c5 -> #2c7196 (colour-blind only)
        Everforest Light: danger (colour-blind) #f57d26 -> #ae4e08 (colour-blind only)
        Flexoki Light: text_secondary #6f6e69 -> #63625e
        Flexoki Light: text_tertiary #b7b5ac -> #6c695d
        Flexoki Light: accent_text #24837b -> #217a72
        Flexoki Light: success #66800b -> #5b730a
        Flexoki Light: warning #ad8301 -> #866501
        Flexoki Light: syn_keyword #66800b -> #506409
        Flexoki Light: syn_function #bc5215 -> #9a4311
        Flexoki Light: syn_type #ad8301 -> #755901
        Flexoki Light: syn_string #24837b -> #1c6761
        Flexoki Light: syn_constant #ad8301 -> #755901
        Flexoki Light: syn_property #205ea6 -> #205da5
        Flexoki Light: syn_punct #6f6e69 -> #5e5d59
        Flexoki Light: syn_comment #6f6e69 -> #5e5d59
        Flexoki Light: syn_tag #205ea6 -> #205da5
        Flexoki Light: danger (colour-blind) #bc5215 -> #af4c14 (colour-blind only)
        Tomorrow: text_secondary #666969 -> #636565
        Tomorrow: text_tertiary #8e908c -> #676965
        Tomorrow: accent_text #4271ae -> #416faa
        Tomorrow: success #718c00 -> #5e7400
        Tomorrow: warning #c99e00 -> #856800
        Tomorrow: state_merged #8959a8 -> #8858a7
        Tomorrow: syn_function #4271ae -> #416fab
        Tomorrow: syn_type #c99e00 -> #876a00
        Tomorrow: syn_string #718c00 -> #607600
        Tomorrow: syn_number #f5871f -> #ab5708
        Tomorrow: syn_constant #f5871f -> #ab5708
        Tomorrow: syn_comment #8e908c -> #6d6e6b
        Tomorrow: syn_heading #718c00 -> #607600
        Tomorrow: graph_lane_4 #c99e00 -> #b79000
        Tomorrow: success (colour-blind) #4271ae -> #406da8 (colour-blind only)
        Tomorrow: danger (colour-blind) #f5871f -> #a85608 (colour-blind only)
        Vitesse Light: bg_app #ffffff -> #f8f8f8
        Vitesse Light: text_secondary #8f908c -> #636461
        Vitesse Light: text_tertiary #c1c1bf -> #6c6c68
        Vitesse Light: danger #ab5959 -> #a75555
        Vitesse Light: warning #bda437 -> #7d6c24
        Vitesse Light: syn_function #59873a -> #4f7834
        Vitesse Light: syn_type #2e8f82 -> #27796e
        Vitesse Light: syn_string #b56959 -> #a35849
        Vitesse Light: syn_number #2f798a -> #2e7687
        Vitesse Light: syn_property #998418 -> #7e6d14
        Vitesse Light: syn_punct #999999 -> #6d6d6d
        Vitesse Light: syn_comment #a0ada0 -> #627162
        Vitesse Light: graph_lane_4 #bda437 -> #ab9432
        Vitesse Light: danger (colour-blind) #a65e2b -> #a15b2a (colour-blind only)
        Iceberg Light: text_secondary #8389a3 -> #52576e
        Iceberg Light: text_tertiary #9fa7bd -> #545e7a
        Iceberg Light: success #668e3d -> #4b682d
        Iceberg Light: danger #cc517a -> #ab325a
        Iceberg Light: warning #c57339 -> #8c5128
        Iceberg Light: state_merged #7759b4 -> #6d4eac
        Iceberg Light: syn_type #668e3d -> #4a682c
        Iceberg Light: syn_string #3f83a6 -> #306580
        Iceberg Light: syn_number #7759b4 -> #6c4dab
        Iceberg Light: syn_constant #7759b4 -> #6c4dab
        Iceberg Light: syn_comment #8389a3 -> #585e77
        Iceberg Light: syn_heading #c57339 -> #8b5128
        Iceberg Light: graph_lane_4 #c57339 -> #c37238
        Iceberg Light: danger (colour-blind) #b6662d -> #8f5023 (colour-blind only)
        Dayfox: success #396847 -> #386746
        Dayfox: warning #ac5402 -> #944802
        Dayfox: syn_type #ac5402 -> #904602
        Dayfox: syn_string #396847 -> #376444
        Dayfox: syn_number #955f61 -> #7b4f50
        Dayfox: syn_constant #7f5152 -> #7b4f50
        Dayfox: syn_comment #837a72 -> #605a54
        Dayfox: danger (colour-blind) #955f61 -> #7f5152 (colour-blind only)
        Horizon Bright: bg_app #fdf0ed -> #f6eae7
        Horizon Bright: text_selection #fbddd5 -> #fadcde
        Horizon Bright: text_tertiary #817b7c -> #635f5f
        Horizon Bright: accent_focus #e84a72 -> #e7406a
        Horizon Bright: accent_text #e84a72 -> #c41944
        Horizon Bright: success #1eb980 -> #13724f
        Horizon Bright: danger #da103f -> #c70f3a
        Horizon Bright: warning #af5427 -> #a04d24
        Horizon Bright: syn_keyword #8a31b9 -> #8730b5
        Horizon Bright: syn_function #1d8991 -> #15656b
        Horizon Bright: syn_type #f77d26 -> #984206
        Horizon Bright: syn_string #f6661e -> #a13a06
        Horizon Bright: syn_number #dc3318 -> #ae2813
        Horizon Bright: syn_constant #dc3318 -> #ae2813
        Horizon Bright: syn_property #da103f -> #b70d35
        Horizon Bright: syn_comment #989190 -> #605a59
        Horizon Bright: syn_tag #da103f -> #b70d35
        Horizon Bright: syn_heading #da103f -> #b70d35
        Horizon Bright: graph_lane_3 #1eb980 -> #1aa06f
        Horizon Bright: graph_lane_4 #f77d26 -> #e76509
        Horizon Bright: graph_lane_6 #ee64ac -> #ec52a2
        Horizon Bright: success (colour-blind) #1d8991 -> #176f75 (colour-blind only)
        Horizon Bright: danger (colour-blind) #f6661e -> #b03f07 (colour-blind only)
        Nord Light: text_selection #e5e9f0 -> #d1e2ea
        Nord Light: accent_solid #88c0d0 -> #408ca1
        Nord Light: accent_focus #88c0d0 -> #3e889d
        Nord Light: accent_text #88c0d0 -> #306a7a
        Nord Light: success #a3be8c -> #516a3c
        Nord Light: danger #bf616a -> #a3424c
        Nord Light: warning #ebcb8b -> #7f5c16
        Nord Light: state_merged #b48ead -> #7f5477
        Nord Light: syn_keyword #81a1c1 -> #466b8f
        Nord Light: syn_function #88c0d0 -> #336f81
        Nord Light: syn_type #8fbcbb -> #436f6e
        Nord Light: syn_string #a3be8c -> #556f3f
        Nord Light: syn_number #b48ead -> #86597e
        Nord Light: syn_constant #81a1c1 -> #466b8f
        Nord Light: syn_tag #81a1c1 -> #466b8f
        Nord Light: syn_heading #88c0d0 -> #336f81
        Nord Light: graph_lane_1 #81a1c1 -> #678db4
        Nord Light: graph_lane_3 #a3be8c -> #719454
        Nord Light: graph_lane_4 #ebcb8b -> #b2811f
        Nord Light: graph_lane_5 #b48ead -> #a87ca0
        Nord Light: graph_lane_6 #88c0d0 -> #4494ab
        Nord Light: success (colour-blind) #81a1c1 -> #436588 (colour-blind only)
        Nord Light: danger (colour-blind) #d08770 -> #9a4c33 (colour-blind only)
        Alabaster: text_secondary #777777 -> #5f5f5f
        Alabaster: text_tertiary #9da39a -> #656b61
        Alabaster: success #448c27 -> #397521
        Alabaster: warning #cb9000 -> #886100
        Alabaster: syn_string #448c27 -> #397621
        Alabaster: syn_punct #777777 -> #686868
        Alabaster: graph_lane_4 #cb9000 -> #bc8600
        Alabaster: danger (colour-blind) #ffbc5d -> #975900 (colour-blind only)
        PaperColor Light: text_secondary #878787 -> #525252
        PaperColor Light: text_tertiary #b2b2b2 -> #5a5a5a
        PaperColor Light: accent_text #005faf -> #005aa6
        PaperColor Light: success #008700 -> #006900
        PaperColor Light: warning #af5f00 -> #884a00
        PaperColor Light: syn_type #d70087 -> #b1006f
        PaperColor Light: syn_string #5f8700 -> #466400
        PaperColor Light: syn_number #d75f00 -> #964200
        PaperColor Light: syn_constant #008700 -> #006b00
        PaperColor Light: syn_punct #0087af -> #006380
        PaperColor Light: syn_comment #878787 -> #5b5b5b
        PaperColor Light: syn_tag #008700 -> #006b00
        PaperColor Light: syn_heading #d70087 -> #b1006f
        PaperColor Light: success (colour-blind) #005faf -> #005aa6 (colour-blind only)
        PaperColor Light: danger (colour-blind) #d75f00 -> #944100 (colour-blind only)
    "]]
    .assert_eq(&report);
}

/// A named theme draws its own colours: its surfaces, text and syntax are the palette's
/// wherever the palette passes, so the derivation cannot drift a theme silently.
#[test]
fn named_themes_keep_their_palette_where_it_passes() {
    for id in ThemeId::ALL {
        let Some(p) = id.palette() else { continue };
        let derived = derive::colors(p, Diffs::RedGreen);
        let c = derived.colors;
        let moved = |token: &str| derived.adjustments.iter().any(|a| a.token == token);
        let s = p.syntax;
        for (token, got, want) in [
            ("bg_panel", c.bg_panel, p.sheet),
            ("bg_raised", c.bg_raised, p.raised),
            ("bg_app", c.bg_app, p.desk),
            ("text_primary", c.text_primary, p.text),
            ("text_secondary", c.text_secondary, p.text_muted),
            ("text_tertiary", c.text_tertiary, p.text_faint),
            ("accent_text", c.accent_text, p.link),
            ("accent_solid", c.accent_solid, p.accent),
            ("success", c.success, p.green),
            ("danger", c.danger, p.red),
            ("warning", c.warning, p.yellow),
            ("state_merged", c.state_merged, p.purple),
            ("syn_text", c.syn_text, s.text),
            ("syn_keyword", c.syn_keyword, s.keyword),
            ("syn_function", c.syn_function, s.function),
            ("syn_type", c.syn_type, s.ty),
            ("syn_string", c.syn_string, s.string),
            ("syn_number", c.syn_number, s.number),
            ("syn_constant", c.syn_constant, s.constant),
            ("syn_property", c.syn_property, s.property),
            ("syn_punct", c.syn_punct, s.punct),
            ("syn_comment", c.syn_comment, s.comment),
            ("syn_tag", c.syn_tag, s.tag),
            ("syn_heading", c.syn_heading, s.heading),
            ("graph_lane_1", c.graph_lane_1, p.lanes[0]),
            ("graph_lane_2", c.graph_lane_2, p.lanes[1]),
        ] {
            // An unrecorded move must be invisible: `note` skips moves under one 8-bit step.
            if !moved(token) {
                assert!(
                    derive::same_on_screen(got, hex(want)),
                    "{}: {token} is {got:?}, its palette colour {want:06x}",
                    id.name()
                );
            }
        }
        // Diff fills are the theme's own green and red over its editor background.
        let greener = |fill: Hsla| gpui::Rgba::from(fill).g > gpui::Rgba::from(c.bg_panel).g;
        assert!(
            greener(c.diff_add_bg) || p.appearance == Appearance::Light,
            "{}",
            id.name()
        );
        assert_eq!(c.diff_marker_add, c.success, "{}", id.name());
    }
}

/// The two Lycoris themes are the design's token tables, untouched.
#[test]
fn lycoris_themes_are_the_design_tables() {
    assert_eq!(*ThemeId::LycorisDark.colors(), Colors::dark());
    assert_eq!(*ThemeId::LycorisLight.colors(), Colors::light());
    assert_eq!(
        *ThemeId::LycorisLight.colorblind_colors(),
        Colors::light().with_colorblind_diffs(Appearance::Light)
    );
    assert_eq!(
        Theme::new(Appearance::Dark),
        Theme::of(ThemeId::LycorisDark)
    );
}

/// The colour-blind palette of a named theme has no red or green in diffs and states: it
/// uses the theme's blue and orange.
#[test]
fn colourblind_named_themes_use_their_blue_and_orange() {
    for id in ThemeId::ALL {
        let Some(p) = id.palette() else { continue };
        let normal = id.colors();
        let colorblind = id.colorblind_colors();
        assert_ne!(colorblind.diff_add_bg, normal.diff_add_bg, "{}", id.name());
        let derived = derive::colors(p, Diffs::BlueOrange).colors;
        assert_eq!(*colorblind, derived);
        assert_eq!(colorblind.bg_panel, normal.bg_panel);
        assert_eq!(colorblind.syn_keyword, normal.syn_keyword);
    }
}

/// Speed: a theme's colours are resolved once per process and every later call returns the
/// same static table, so a switch is a copy and nothing is computed per frame.
#[test]
fn theme_colours_are_resolved_once_into_static_tables() {
    for id in ThemeId::ALL {
        assert!(std::ptr::eq(id.colors(), id.colors()), "{}", id.name());
        assert!(std::ptr::eq(id.colorblind_colors(), id.colorblind_colors()));
        assert_eq!(Theme::of(id).colors, *id.colors());
    }
}

/// Speed: the first window waits for the theme it shows, not for all of them.
#[test]
fn asking_for_a_theme_resolves_that_one_alone() {
    let table = Table::new();
    for _ in 0..2 {
        let colors = table.get(ThemeId::Dracula, Diffs::RedGreen);
        assert_eq!(colors, ThemeId::Dracula.colors());
        assert_eq!(table.len(), 1);
    }
    let colorblind = table.get(ThemeId::Dracula, Diffs::BlueOrange);
    assert_eq!(colorblind, ThemeId::Dracula.colorblind_colors());
    assert_eq!(table.len(), 2);
}

#[test]
fn keys_round_trip_and_lists_partition_the_registry() {
    let mut seen = std::collections::HashSet::new();
    for (appearance, list) in [
        (Appearance::Dark, ThemeId::DARK),
        (Appearance::Light, ThemeId::LIGHT),
    ] {
        assert_eq!(list[0], ThemeId::lycoris(appearance), "Lycoris comes first");
        for id in list {
            assert_eq!(id.appearance(), appearance, "{}", id.name());
            assert_eq!(ThemeId::from_key(appearance, id.key()), Some(id));
            assert!(seen.insert(id), "{id:?} listed twice");
            assert_eq!(ThemeId::ALL[id.index()], id);
        }
    }
    assert_eq!(seen.len(), ThemeId::ALL.len());
    assert_eq!(
        ThemeId::from_key(Appearance::Dark, "dracula"),
        Some(ThemeId::Dracula)
    );
    assert_eq!(
        ThemeId::from_key(Appearance::Light, "dracula"),
        None,
        "a dark theme"
    );
    assert_eq!(
        ThemeId::from_key(Appearance::Light, "lycoris"),
        Some(ThemeId::LycorisLight)
    );
    assert_eq!(ThemeId::from_key(Appearance::Dark, "a-newer-theme"), None);
}

/// Every named theme is attributed in the notices file shipped with the licences.
#[test]
fn every_named_theme_is_attributed_in_the_notices() {
    let notices = include_str!("../../../../assets/themes/THEME-NOTICES");
    for id in ThemeId::ALL {
        if id.palette().is_some() {
            assert!(
                notices.contains(id.name()),
                "{} is missing from THEME-NOTICES",
                id.name()
            );
        }
    }
}

/// The default accent keeps a named theme's own accent; a curated accent recolours it and
/// keeps its luminance, so the theme's contrasts hold.
#[test]
fn accents_on_named_themes() {
    let dracula = *ThemeId::Dracula.colors();
    assert_eq!(dracula.with_accent(AccentColor::Designed), dracula);
    assert_eq!(AccentColor::Designed.solid_on(&dracula), hex(0x00bd_93f9));
    let teal = dracula.with_accent(Accent::Teal.into());
    assert_ne!(teal.accent_solid, dracula.accent_solid);
    let ratio = |c: &Colors| contrast_ratio(c.accent_text, c.bg_panel);
    assert!((ratio(&teal) - ratio(&dracula)).abs() < 0.05);
}

/// A mark drawn inside another of its hue stays visible on it in every theme: a changed
/// word on its changed line, and the current find match among the other matches. A theme
/// whose text leaves little room for tints gets fainter pairs, never two equal fills.
#[test]
fn a_highlight_inside_another_stands_off_it_in_every_theme() {
    let mut failures = Vec::new();
    for (theme, c) in every_theme() {
        for (name, inner, outer) in [
            ("added word on its line", c.diff_add_word, c.diff_add_bg),
            ("removed word on its line", c.diff_del_word, c.diff_del_bg),
            (
                "current find match among the matches",
                c.find_match_current,
                c.find_match,
            ),
        ] {
            let ratio = contrast_ratio(inner, outer);
            if ratio < HIGHLIGHT_STEP {
                failures.push(format!(
                    "{theme}: {name} steps {ratio:.3}, needs {HIGHLIGHT_STEP}"
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The least step between a highlight and the highlight it sits in: about three 8-bit steps
/// of the fill. Solarized's body text sits so close to its floor on the editor that every
/// tint stays faint; its current find match is the tightest pair (1.021 in the dark theme).
const HIGHLIGHT_STEP: f32 = 1.02;
