//! Colour tokens for both appearances.
#![expect(
    clippy::unreadable_literal,
    reason = "colours are written as 0xrrggbb, like the design tables"
)]

use gpui::{Hsla, rgb};

use crate::Appearance;

/// Declares [`Colors`] and its two palettes from one table, so a token can never exist in one
/// appearance and be missing from the other.
macro_rules! colors {
    ($( $(#[doc = $doc:literal])+ $name:ident: $dark:expr, $light:expr; )+) => {
        /// Every colour token of one appearance. Field names mirror the design tokens with
        /// dots replaced by underscores (`text.secondary` is `text_secondary`).
        #[derive(Clone, Copy, Debug, PartialEq)]
        pub struct Colors {
            $( $(#[doc = $doc])+ pub $name: Hsla, )+
        }

        impl Colors {
            /// The dark palette.
            pub fn dark() -> Self {
                Self { $( $name: $dark, )+ }
            }

            /// The light palette.
            pub fn light() -> Self {
                Self { $( $name: $light, )+ }
            }
        }
    };
}

colors! {
    // Chrome.
    /// Desk: title bar, sidebar, status bar. The sheet is told apart from it by fill alone
    /// (no outline), so on dark the desk sits a clear step below the sheet.
    bg_app: hex(0x0a0a0a), hex(0xf3f3f3);
    /// The sheet: all working content.
    bg_panel: hex(0x151515), hex(0xffffff);
    /// Segmented track, code blocks, ref chips, log viewer.
    bg_inset: hex(0x111111), hex(0xfafafa);
    /// Menus, popovers, palette, dialogs, tooltips, toasts: a step above the sheet with an
    /// elevation shadow (and the scrim behind dialogs), no outline.
    bg_raised: hex(0x1c1c1c), hex(0xffffff);
    /// Text fields, selects, segmented tracks, secondary buttons and checkboxes on the
    /// sheet: a filled box a step off the sheet, with no outline ("fills, not strokes").
    bg_field: hex(0x222222), hex(0xf3f3f3);
    /// The same on the desk (the title bar's command box, status-bar controls). Lighter than
    /// the desk in both themes: a darker box on the light desk would drop placeholder text
    /// below 4.5:1.
    bg_field_app: hex(0x1c1c1c), hex(0xffffff);
    /// The same inside menus, popovers and dialogs: the sheet's value, so a control reads the
    /// same wherever it is placed, a visible step off both surfaces.
    bg_field_raised: hex(0x222222), hex(0xf3f3f3);
    /// Hover on a filled control (secondary button, select, segment) on the sheet.
    field_hover: hex(0x292929), hex(0xebebeb);
    /// Hover on a filled control on the desk.
    field_hover_app: hex(0x242424), hex(0xf9f9f9);
    /// Hover on a filled control in a menu, popover or dialog.
    field_hover_raised: hex(0x2a2a2a), hex(0xebebeb);
    /// A comment, review or composer card in a conversation: a large area a faint step off
    /// the sheet, so cards read as cards without an outline.
    bg_card: hex(0x1a1a1a), hex(0xf8f8f8);
    /// The selected segment of a segmented control: a brighter fill on its track.
    control_selected: hex(0x323232), hex(0xffffff);
    /// Label, ref and branch chips and keycaps: a translucent tint, so one value reads on
    /// the desk, the sheet, a selected row and a menu alike.
    chip_fill: alpha(0xffffff, 0.07), alpha(0x000000, 0.05);
    /// Hover on desk surfaces (nav rows, title-bar buttons).
    hover_app: hex(0x181818), hex(0xe9e9e9);
    /// Hover on rows and ghost buttons in the sheet.
    hover_panel: hex(0x1d1d1d), hex(0xf4f4f4);
    /// Hover inside menus and the palette.
    hover_raised: hex(0x262626), hex(0xf1f1f1);
    /// Pressed ghost and secondary controls; a select whose list is open.
    pressed: hex(0x232323), hex(0xe8e8e8);
    /// Selected nav row in the sidebar (always neutral).
    sel_app: hex(0x1e1e1e), hex(0xe5e5e5);
    /// Selection in an unfocused panel; toggled-on icon button.
    sel_panel: hex(0x222222), hex(0xeeeeee);
    /// Selection in the focused panel.
    accent_subtle: hex(0x1c2c3c), hex(0xe4eef8);
    /// Keyboard highlight in menus and the palette.
    accent_subtle_raised: hex(0x233649), hex(0xe4eef8);
    /// Selected text in fields, diffs and Markdown.
    text_selection: hex(0x23415e), hex(0xc6dcf0);
    /// Sheet outline, dividers between regions and rows.
    border_subtle: hex(0x232323), hex(0xe8e8e8);
    /// Strokes kept on purpose: the rules between keycap-like marks and the few
    /// boxes listed there. Surfaces and controls use fills instead.
    border_default: hex(0x2c2c2c), hex(0xdadada);
    /// Splitter hover, the neutral squares of a diffstat bar, and the ring around a label
    /// dot too pale to see.
    border_strong: hex(0x3d3d3d), hex(0xc4c4c4);
    /// Checkbox and radio outline, toggle track off.
    control_border: hex(0x6a6a6a), hex(0x949494);
    /// Body text, values, file names.
    text_primary: hex(0xececec), hex(0x171717);
    /// Nav labels at rest, metadata, ghost button labels, hints.
    text_secondary: hex(0xa3a3a3), hex(0x5c5c5c);
    /// Counts, directories, placeholders, line numbers, timestamps.
    text_tertiary: hex(0x8a8a8a), hex(0x6e6e6e);
    /// Disabled labels: at least 2:1 on every surface a disabled control sits on.
    text_disabled: hex(0x565656), hex(0xa3a3a3);
    /// Icons at rest.
    icon_default: hex(0x999999), hex(0x666666);
    /// Icons on hover and in selected rows.
    icon_strong: hex(0xececec), hex(0x171717);
    /// Checkbox fill, toggle on, focus rings that need a solid fill.
    accent_solid: hex(0x398ad6), hex(0x1c73c5);
    /// Links and accent-coloured text.
    accent_text: hex(0x7ab4f0), hex(0x1764b0);
    /// Focus rings.
    accent_focus: hex(0x5aa3ec), hex(0x1c73c5);
    /// Primary button fill.
    primary_bg: hex(0xececec), hex(0x171717);
    /// Primary button hover.
    primary_hover: hex(0xffffff), hex(0x2e2e2e);
    /// Primary button pressed.
    primary_pressed: hex(0xd6d6d6), hex(0x3a3a3a);
    /// Primary button label.
    primary_text: hex(0x111111), hex(0xffffff);
    /// Avatar placeholder fill.
    avatar_bg: hex(0x2a2a2a), hex(0xe2e2e2);
    /// Check marks, mixed bars and radio centres on `accent.solid`, and toggle knobs.
    control_knob: hex(0xffffff), hex(0xffffff);
    /// Dims the window behind dialogs.
    scrim: alpha(0x000000, 0.50), alpha(0x000000, 0.20);

    // Status and GitHub state.
    /// Added, check passed, open, approved.
    success: hex(0x5ec48a), hex(0x1d7a45);
    /// Background of a success state chip.
    success_subtle: hex(0x15291d), hex(0xe9f5ed);
    /// Removed, check failed, closed, changes requested, errors.
    danger: hex(0xf0786f), hex(0xbd3029);
    /// Background of a danger state chip.
    danger_subtle: hex(0x2c1817), hex(0xfbecec);
    /// Danger button hover: `danger` 6 % lighter (dark) or darker (light).
    danger_hover: hex(0xf3928b), hex(0xa42a24);
    /// Danger button pressed: `danger` 10 % lighter (dark) or darker (light).
    danger_pressed: hex(0xf5a39d), hex(0x932520);
    /// Modified, pending, warnings.
    warning: hex(0xe2b158), hex(0x8c5d0c);
    /// Background of a warning state chip and the pending label.
    warning_subtle: hex(0x2a2314), hex(0xfaf2e2);
    /// Merged pull request, issue closed as completed. The only purple, semantic only.
    state_merged: hex(0xab8cec), hex(0x7246c7);
    /// Background of a merged state chip.
    merged_subtle: hex(0x231d33), hex(0xf1ecfa);
    /// Draft, skipped, cancelled, not planned.
    state_neutral: hex(0xa3a3a3), hex(0x5c5c5c);

    // Diff and conflicts.
    /// Added line.
    diff_add_bg: hex(0x13261a), hex(0xe8f6ec);
    /// Line-number cells of added lines.
    diff_add_gutter: hex(0x183320), hex(0xd6efdd);
    /// Changed span inside an added line.
    diff_add_word: hex(0x1a3a25), hex(0xc8ebd1);
    /// Removed line.
    diff_del_bg: hex(0x2a1517), hex(0xfdecec);
    /// Line-number cells of removed lines.
    diff_del_gutter: hex(0x361a1d), hex(0xf9dcdc);
    /// Changed span inside a removed line.
    diff_del_word: hex(0x451c21), hex(0xf9d2d2);
    /// The `+` marker glyph.
    diff_marker_add: hex(0x5ec48a), hex(0x1d7a45);
    /// The `−` marker glyph.
    diff_marker_del: hex(0xf0786f), hex(0xbd3029);
    /// Hunk header row.
    diff_hunk_bg: hex(0x121b26), hex(0xeef4fb);
    /// Hunk header text.
    diff_hunk_text: hex(0x8fb0d4), hex(0x3d5f85);
    /// Filler cells on the missing side in split view.
    diff_empty: hex(0x121212), hex(0xf7f7f7);
    /// A find match in the diff and file viewers. Not in the design tables: an amber tint
    /// that reads apart from the red and green line colours, holding the word-highlight
    /// contrast floor for syntax text (3.5:1).
    find_match: hex(0x2e2814), hex(0xfcf1c4);
    /// The current find match: a stronger step of the same tint.
    find_match_current: hex(0x3d3216), hex(0xf7e29a);
    /// "Current" (ours) conflict block.
    conflict_ours_bg: hex(0x132235), hex(0xe6f0fb);
    /// "Incoming" (theirs) conflict block.
    conflict_theirs_bg: hex(0x2b2312), hex(0xfbf1dc);
    /// Common ancestor conflict block (diff3).
    conflict_base_bg: hex(0x1f1f1f), hex(0xf2f2f2);

    // Syntax.
    /// Default text and variables.
    syn_text: hex(0xe2e2e2), hex(0x1f1f1f);
    /// Keywords, storage, operator words, `self`.
    syn_keyword: hex(0xe8a0bf), hex(0xb0306a);
    /// Functions, methods, macros.
    syn_function: hex(0x8db8f0), hex(0x1f5fb0);
    /// Types, classes, traits, attributes.
    syn_type: hex(0xe7c78c), hex(0x86570a);
    /// Strings, chars, regexes.
    syn_string: hex(0x9ed3a6), hex(0x22753a);
    /// Numbers and booleans.
    syn_number: hex(0xf0ad86), hex(0xa64b17);
    /// Constants, enum variants, lifetimes.
    syn_constant: hex(0xc4a5f0), hex(0x6a3fc0);
    /// Fields, properties, keys.
    syn_property: hex(0xc6d4e3), hex(0x2b4d70);
    /// Punctuation and operators.
    syn_punct: hex(0xa8a8a8), hex(0x5c5c5c);
    /// Comments and doc comments.
    syn_comment: hex(0x8a8a8a), hex(0x6e6e6e);
    /// Markup tags.
    syn_tag: hex(0xf09a9a), hex(0xb02a2a);
    /// Markup headings (rendered at weight 600).
    syn_heading: hex(0xececec), hex(0x171717);

    // History graph lanes, assigned per branch in a stable order.
    /// Lane 1 (the default branch).
    graph_lane_1: hex(0x7aa7d9), hex(0x3f72ad);
    /// Lane 2 (the current branch).
    graph_lane_2: hex(0xd79ab9), hex(0xb04f83);
    /// Lane 3.
    graph_lane_3: hex(0x8cc5a0), hex(0x3d8a57);
    /// Lane 4.
    graph_lane_4: hex(0xd9b77a), hex(0x9a6b16);
    /// Lane 5.
    graph_lane_5: hex(0xa99be0), hex(0x6a55c0);
    /// Lane 6.
    graph_lane_6: hex(0x7cc3c9), hex(0x2f8a91);
}

impl Colors {
    /// The palette for `appearance`.
    pub fn for_appearance(appearance: Appearance) -> Self {
        match appearance {
            Appearance::Dark => Self::dark(),
            Appearance::Light => Self::light(),
        }
    }

    /// Swaps red/green diff and state colours for the blue/orange palette, the
    /// "Colour-blind friendly diffs" setting.
    #[must_use]
    pub fn with_colorblind_diffs(self, appearance: Appearance) -> Self {
        // The design lists no gutter colours for this palette; like the default palette's,
        // each gutter is the line colour one step towards the word highlight (about 60 %
        // of the way), so no red or green remains.
        let (add_bg, add_gutter, add_word, del_bg, del_gutter, del_word, add, del) =
            match appearance {
                Appearance::Dark => (
                    0x11233a, 0x173150, 0x1b3a5e, 0x2e1d0f, 0x3f2812, 0x4a2f14, 0x7ab4f0, 0xe2a35a,
                ),
                Appearance::Light => (
                    0xe7f0fb, 0xd2e4f7, 0xc4dcf5, 0xfdf0e3, 0xf9e2c9, 0xf7d9b8, 0x1764b0, 0xa35a10,
                ),
            };
        Self {
            diff_add_bg: hex(add_bg),
            diff_add_gutter: hex(add_gutter),
            diff_add_word: hex(add_word),
            diff_del_bg: hex(del_bg),
            diff_del_gutter: hex(del_gutter),
            diff_del_word: hex(del_word),
            diff_marker_add: hex(add),
            diff_marker_del: hex(del),
            success: hex(add),
            danger: hex(del),
            danger_hover: shift_lightness(hex(del), appearance, 0.06),
            danger_pressed: shift_lightness(hex(del), appearance, 0.10),
            ..self
        }
    }

    /// The colour of history graph lane `index`, cycling through the six lane colours.
    pub fn graph_lane(&self, index: usize) -> Hsla {
        match index % 6 {
            0 => self.graph_lane_1,
            1 => self.graph_lane_2,
            2 => self.graph_lane_3,
            3 => self.graph_lane_4,
            4 => self.graph_lane_5,
            _ => self.graph_lane_6,
        }
    }

    /// The colour of quiet metadata (a time, an age, a count) on a row that can be drawn on
    /// any of `fills`: `text.tertiary` where it keeps the 4.5:1 floor for text on every
    /// one of them, `text.secondary` otherwise.
    ///
    /// Tertiary passes on the resting app, panel and raised surfaces and on the panel's
    /// hover, but selection fills and the hovers of the sidebar and of raised surfaces drop
    /// it to about 4:1. A resting row passes its surface and that surface's hover fill (the
    /// pointer may be over it); a selected row uses `text.secondary`, as list rows do.
    pub fn meta_text_on(&self, fills: &[Hsla]) -> Hsla {
        let readable = fills
            .iter()
            .all(|&fill| contrast_ratio(self.text_tertiary, fill) >= MIN_TEXT_CONTRAST);
        if readable {
            self.text_tertiary
        } else {
            self.text_secondary
        }
    }
}

/// The lowest contrast ratio allowed for secondary and tertiary text.
const MIN_TEXT_CONTRAST: f32 = 4.5;

/// The WCAG 2.x contrast ratio between two opaque colours (1 to 21), computed with the sRGB
/// formula the design's contrast table uses.
pub(crate) fn contrast_ratio(a: Hsla, b: Hsla) -> f32 {
    let (la, lb) = (relative_luminance(a), relative_luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// The WCAG relative luminance of an opaque colour (0 for black, 1 for white).
pub(crate) fn relative_luminance(color: Hsla) -> f32 {
    let c = gpui::Rgba::from(color);
    let linear = |v: f32| {
        if v <= 0.040_45 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b)
}

pub(crate) fn hex(value: u32) -> Hsla {
    rgb(value).into()
}

/// Lightens a colour by `amount` on dark surfaces or darkens it on light ones, the way the
/// design derives hover and pressed fills of solid buttons.
pub(crate) fn shift_lightness(color: Hsla, appearance: Appearance, amount: f32) -> Hsla {
    let l = match appearance {
        Appearance::Dark => color.l + amount,
        Appearance::Light => color.l - amount,
    };
    Hsla {
        l: l.clamp(0., 1.),
        ..color
    }
}

fn alpha(value: u32, opacity: f32) -> Hsla {
    let mut color = rgb(value);
    color.a = opacity;
    color.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[track_caller]
    fn check(pair: &str, fg: fn(&Colors) -> Hsla, bg: fn(&Colors) -> Hsla, dark: f32, light: f32) {
        for (name, colors, want) in [
            ("dark", Colors::dark(), dark),
            ("light", Colors::light(), light),
        ] {
            let got = contrast_ratio(fg(&colors), bg(&colors));
            assert!(
                (got - want).abs() < 0.02,
                "{pair} ({name}): got {got:.2}, design says {want}"
            );
        }
    }

    /// The design's checked contrast table, recomputed from the tokens.
    #[test]
    fn contrast_matches_the_design_table() {
        check(
            "text.primary on app",
            |c| c.text_primary,
            |c| c.bg_app,
            16.76,
            16.16,
        );
        check(
            "text.primary on panel",
            |c| c.text_primary,
            |c| c.bg_panel,
            15.46,
            17.93,
        );
        check(
            "text.primary on raised",
            |c| c.text_primary,
            |c| c.bg_raised,
            14.43,
            17.93,
        );
        check(
            "text.secondary on app",
            |c| c.text_secondary,
            |c| c.bg_app,
            7.85,
            6.03,
        );
        check(
            "text.secondary on panel",
            |c| c.text_secondary,
            |c| c.bg_panel,
            7.24,
            6.69,
        );
        check(
            "text.tertiary on app",
            |c| c.text_tertiary,
            |c| c.bg_app,
            5.73,
            4.60,
        );
        check(
            "text.tertiary on panel",
            |c| c.text_tertiary,
            |c| c.bg_panel,
            5.29,
            5.10,
        );
        check(
            "text.tertiary on raised",
            |c| c.text_tertiary,
            |c| c.bg_raised,
            4.94,
            5.10,
        );
        check(
            "text.tertiary on field",
            |c| c.text_tertiary,
            |c| c.bg_field,
            4.61,
            4.60,
        );
        check(
            "text.tertiary on hover",
            |c| c.text_tertiary,
            |c| c.hover_panel,
            4.88,
            4.64,
        );
        check(
            "text.primary on selection",
            |c| c.text_primary,
            |c| c.accent_subtle,
            12.05,
            15.27,
        );
        check(
            "accent.text on panel",
            |c| c.accent_text,
            |c| c.bg_panel,
            8.36,
            6.02,
        );
        check(
            "control.border vs panel",
            |c| c.control_border,
            |c| c.bg_panel,
            3.38,
            3.03,
        );
        check(
            "primary.text on primary",
            |c| c.primary_text,
            |c| c.primary_bg,
            15.98,
            17.93,
        );
        check(
            "success on panel",
            |c| c.success,
            |c| c.bg_panel,
            8.47,
            5.35,
        );
        check("danger on panel", |c| c.danger, |c| c.bg_panel, 6.63, 5.80);
        check(
            "warning on panel",
            |c| c.warning,
            |c| c.bg_panel,
            9.27,
            5.70,
        );
        check(
            "merged on panel",
            |c| c.state_merged,
            |c| c.bg_panel,
            6.69,
            6.15,
        );
        check(
            "hunk text on hunk",
            |c| c.diff_hunk_text,
            |c| c.diff_hunk_bg,
            7.71,
            5.98,
        );
    }

    /// Quiet text on selection fills (4.5:1). `text.tertiary` misses the floor there
    /// (4.1:1 on `accent.subtle` in dark, 4.4:1 on `sel.panel` in light), which is why
    /// selected rows draw their secondary text in `text.secondary`; this checks that it holds
    /// on every selection fill in both themes.
    #[test]
    fn selected_rows_keep_their_secondary_text_readable() {
        for colors in [Colors::dark(), Colors::light()] {
            for fill in [
                colors.accent_subtle,
                colors.accent_subtle_raised,
                colors.sel_panel,
                colors.sel_app,
            ] {
                assert!(
                    contrast_ratio(colors.text_secondary, fill) >= 4.5,
                    "{fill:?}"
                );
            }
            assert!(contrast_ratio(colors.text_tertiary, colors.accent_subtle) < 4.5);
        }
    }

    /// Disabled labels stay legible as text (2:1) on every surface a disabled control
    /// sits on, including the pressed fill of a disabled primary button such as "Commit" and
    /// the filled box of a disabled field, select or secondary button on the desk, the
    /// sheet and in a dialog.
    #[test]
    fn disabled_text_is_legible_on_every_surface() {
        for colors in [Colors::dark(), Colors::light()] {
            for fill in [
                colors.bg_app,
                colors.bg_panel,
                colors.bg_raised,
                colors.hover_app,
                colors.pressed,
                colors.bg_field,
                colors.bg_field_app,
                colors.bg_field_raised,
            ] {
                assert!(
                    contrast_ratio(colors.text_disabled, fill) >= 2.0,
                    "{fill:?}"
                );
            }
        }
    }

    /// Metadata a row draws itself keeps tertiary where it is readable and steps up to
    /// secondary exactly where it is not: on every resting surface, hover and selection fill
    /// it reaches 4.5:1, and the resting panel (with its hover) keeps the quieter tertiary.
    #[test]
    fn row_metadata_is_readable_on_every_row_fill() {
        for colors in [Colors::dark(), Colors::light()] {
            for fill in [
                colors.bg_app,
                colors.bg_panel,
                colors.bg_raised,
                colors.hover_app,
                colors.hover_panel,
                colors.hover_raised,
                colors.sel_app,
                colors.sel_panel,
                colors.accent_subtle,
                colors.accent_subtle_raised,
            ] {
                let meta = colors.meta_text_on(&[fill]);
                assert!(
                    contrast_ratio(meta, fill) >= MIN_TEXT_CONTRAST,
                    "{meta:?} on {fill:?}"
                );
            }
            assert_eq!(
                colors.meta_text_on(&[colors.bg_panel, colors.hover_panel]),
                colors.text_tertiary
            );
            assert_eq!(
                colors.meta_text_on(&[colors.accent_subtle]),
                colors.text_secondary
            );
            // One unreadable fill among several is enough to step up.
            assert_eq!(
                colors.meta_text_on(&[colors.bg_raised, colors.accent_subtle_raised]),
                colors.text_secondary
            );
        }
        // The light sidebar's selection, which the design review measured at 4.05:1.
        let light = Colors::light();
        assert_eq!(light.meta_text_on(&[light.sel_app]), light.text_secondary);
    }

    /// Syntax text stays readable on find matches (3.5:1 on highlights).
    #[test]
    fn syntax_text_is_readable_on_find_matches() {
        for colors in [Colors::dark(), Colors::light()] {
            for background in [colors.find_match, colors.find_match_current] {
                for text in [colors.syn_text, colors.syn_keyword, colors.syn_comment] {
                    assert!(
                        contrast_ratio(text, background) >= 3.5,
                        "{text:?} on {background:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn colorblind_palette_replaces_red_and_green() {
        let colors = Colors::dark().with_colorblind_diffs(Appearance::Dark);
        assert_eq!(colors.diff_marker_add, hex(0x7ab4f0));
        assert_eq!(colors.success, colors.diff_marker_add);
        assert_eq!(colors.danger, colors.diff_marker_del);
        assert_eq!(colors.bg_panel, Colors::dark().bg_panel);
    }

    /// The derived colour-blind gutters keep the gutter contrast floor (line numbers are
    /// `text.secondary`, 4.5) and sit between the line and word tints.
    #[test]
    fn colorblind_gutters_are_readable_and_between_line_and_word() {
        for appearance in [Appearance::Dark, Appearance::Light] {
            let c = Colors::for_appearance(appearance).with_colorblind_diffs(appearance);
            for (gutter, line, word) in [
                (c.diff_add_gutter, c.diff_add_bg, c.diff_add_word),
                (c.diff_del_gutter, c.diff_del_bg, c.diff_del_word),
            ] {
                assert!(
                    contrast_ratio(c.text_secondary, gutter) >= 4.5,
                    "{appearance:?}"
                );
                let (g, l, w) = (gutter.l, line.l, word.l);
                assert!(
                    g.min(l).max(w.min(l)) <= g && g <= l.max(w),
                    "{appearance:?}"
                );
            }
            assert_ne!(
                c.diff_add_gutter,
                Colors::for_appearance(appearance).diff_add_gutter
            );
        }
    }

    #[test]
    fn graph_lanes_cycle() {
        let colors = Colors::light();
        assert_eq!(colors.graph_lane(0), colors.graph_lane_1);
        assert_eq!(colors.graph_lane(7), colors.graph_lane_2);
    }

    /// `top` (possibly translucent) painted over the opaque `under`.
    fn over(top: Hsla, under: Hsla) -> Hsla {
        let (t, u) = (gpui::Rgba::from(top), gpui::Rgba::from(under));
        let mix = |a: f32, b: f32| a * t.a + b * (1. - t.a);
        gpui::Rgba {
            r: mix(t.r, u.r),
            g: mix(t.g, u.g),
            b: mix(t.b, u.b),
            a: 1.,
        }
        .into()
    }

    /// Controls are told apart from their surface by fill alone, so every filled
    /// box must still read as a box on its surface, a selected segment as brighter than its
    /// track, and the text drawn on each must keep the 4.5:1 floor.
    #[test]
    fn fills_stand_off_their_surface_and_keep_text_readable() {
        const VISIBLE_STEP: f32 = 1.07;
        for (name, c) in [("dark", Colors::dark()), ("light", Colors::light())] {
            let surfaces = [
                ("desk", c.bg_app, c.bg_field_app, c.field_hover_app),
                ("sheet", c.bg_panel, c.bg_field, c.field_hover),
                (
                    "raised",
                    c.bg_raised,
                    c.bg_field_raised,
                    c.field_hover_raised,
                ),
            ];
            for (surface, bg, field, hover) in surfaces {
                let step = contrast_ratio(field, bg);
                assert!(step >= VISIBLE_STEP, "{name} field on {surface}: {step:.3}");
                let placeholder = contrast_ratio(c.text_tertiary, field);
                assert!(
                    placeholder >= MIN_TEXT_CONTRAST,
                    "{name} placeholder on {surface} field: {placeholder:.2}"
                );
                let label = contrast_ratio(c.text_primary, hover);
                assert!(
                    label >= MIN_TEXT_CONTRAST,
                    "{name} label on {surface} hover: {label:.2}"
                );
                let chip = over(c.chip_fill, bg);
                assert!(contrast_ratio(chip, bg) >= 1.05, "{name} chip on {surface}");
                let text = contrast_ratio(c.text_secondary, chip);
                assert!(
                    text >= MIN_TEXT_CONTRAST,
                    "{name} chip text on {surface}: {text:.2}"
                );
            }
            let selected = contrast_ratio(c.control_selected, c.bg_field);
            assert!(
                selected >= 1.1,
                "{name} selected segment on its track: {selected:.3}"
            );
            // Cards are large, so a fainter step reads; a field inside one must still show.
            let card = contrast_ratio(c.bg_card, c.bg_panel);
            assert!(card >= 1.04, "{name} card on the sheet: {card:.3}");
            let field = contrast_ratio(c.bg_field, c.bg_card);
            assert!(field >= 1.04, "{name} field in a card: {field:.3}");
            let meta = contrast_ratio(c.text_tertiary, c.bg_card);
            assert!(
                meta >= MIN_TEXT_CONTRAST,
                "{name} metadata in a card: {meta:.2}"
            );
            let chip = over(c.chip_fill, c.accent_subtle);
            let text = contrast_ratio(c.text_secondary, chip);
            assert!(
                text >= MIN_TEXT_CONTRAST,
                "{name} chip text on a selected row: {text:.2}"
            );
        }
    }
}
