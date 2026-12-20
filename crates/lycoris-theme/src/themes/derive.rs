//! Maps a named theme's [`Palette`] to every [`Colors`] token.
//!
//! The rules, in the order tokens are built:
//!
//! 1. **Surfaces** come from the palette: desk, sheet and raised are the theme's side bar,
//!    editor and popup backgrounds, the inset is halfway between desk and sheet. The desk is
//!    moved away from the sheet only if the two would not read apart without an outline.
//! 2. **Fills** (fields, hovers, selections, cards, dividers) are the surface they sit on
//!    stepped towards the theme's text colour until they reach the contrast step the design's
//!    own palette has (a field 1.15:1 off the dark sheet, and so on). Solving for the
//!    ratio, not a fixed mix, gives every theme the same weight of fill whatever its
//!    background's lightness. Light themes step fields on the desk and selected segments
//!    towards white, as the design does.
//! 3. **Accent and state tints** (selection, success chip, diff lines, conflict blocks,
//!    find matches) are the theme's hue laid over its editor background at fixed strengths,
//!    the way the editor themes themselves draw diffs: an alpha overlay. A tint too strong
//!    for the theme's own text is weakened; a changed line and the other find matches then
//!    keep their design share of the changed word and the current match drawn on them, so
//!    the two never weaken into one colour (`tint_pair`).
//! 4. **Text and marks** are the palette's, checked against every fill they are drawn on.
//!    A colour below its floor (4.5:1 for text, 3.5:1 for syntax on highlights, 3:1 for
//!    focus rings, control outlines and graph lanes) is moved along its own hue and
//!    saturation, lighter on dark themes and darker on light ones, to the nearest lightness
//!    that passes. Each such move is an [`Adjustment`].
//!
//! Tokens derived from other tokens (hover steps, the disabled text, hunk-header text) are
//! solved to pass directly and are not adjustments: only a palette value that had to change
//! is one.

use gpui::{Hsla, Rgba, hsla};

use super::palette::{Palette, Translucent};
use crate::Appearance;
use crate::colors::{Colors, contrast_ratio, hex, shift_lightness};

/// Which hues diffs and success/failure states use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Diffs {
    /// The theme's green and red.
    RedGreen,
    /// The theme's blue and orange (the colour-blind friendly setting).
    BlueOrange,
}

/// A palette colour the derivation had to move to reach a contrast floor.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Adjustment {
    /// The token it became.
    pub token: &'static str,
    /// The palette's colour.
    pub from: Hsla,
    /// The colour used.
    pub to: Hsla,
}

/// The derived colours and the palette values that had to move.
pub(crate) struct Derived {
    /// Every token.
    pub colors: Colors,
    /// The palette values that moved, in the order the tokens were built.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "read by the adjustment test; the app needs only the colours"
        )
    )]
    pub adjustments: Vec<Adjustment>,
}

/// Body text, secondary and tertiary text.
const TEXT: f32 = 4.5;
/// Syntax colours on find matches and changed-word highlights.
const HIGHLIGHT_TEXT: f32 = 3.5;
/// Non-text marks that must be seen: focus rings, control outlines, graph lanes, the check
/// glyph (WCAG 1.4.11).
const MARK: f32 = 3.0;
/// Disabled labels.
const DISABLED: f32 = 2.0;
/// How far the desk must stand off the sheet without an outline.
const DESK_STEP: f32 = 1.06;
/// How far the text selection must stand off the sheet to be seen.
const SELECTION_STEP: f32 = 1.15;

/// The lane tokens, in order, for adjustment notes.
const LANES: [&str; 6] = [
    "graph_lane_1",
    "graph_lane_2",
    "graph_lane_3",
    "graph_lane_4",
    "graph_lane_5",
    "graph_lane_6",
];

/// Contrast steps of fills over the surface they sit on, `(dark, light)`, measured on the
/// design's own palette so a named theme's controls weigh what Lycoris's do.
mod steps {
    pub(super) const FIELD: (f32, f32) = (1.15, 1.11);
    pub(super) const FIELD_APP: (f32, f32) = (1.16, 1.11);
    pub(super) const FIELD_RAISED: f32 = 1.07;
    pub(super) const FIELD_HOVER: f32 = 1.07;
    pub(super) const FIELD_HOVER_APP: f32 = 1.05;
    pub(super) const CARD: f32 = 1.05;
    pub(super) const SELECTED_SEGMENT: (f32, f32) = (1.24, 1.1);
    pub(super) const HOVER_APP: f32 = 1.09;
    pub(super) const HOVER_PANEL: f32 = 1.09;
    pub(super) const HOVER_RAISED: f32 = 1.12;
    pub(super) const PRESSED: f32 = 1.13;
    pub(super) const SEL_APP: (f32, f32) = (1.18, 1.13);
    pub(super) const SEL_PANEL: f32 = 1.13;
    pub(super) const BORDER_SUBTLE: (f32, f32) = (1.16, 1.2);
    pub(super) const BORDER_DEFAULT: (f32, f32) = (1.25, 1.4);
    pub(super) const BORDER_STRONG: (f32, f32) = (1.5, 1.75);
    pub(super) const CONTROL_BORDER: (f32, f32) = (3.4, 3.1);
    pub(super) const AVATAR: f32 = 1.25;
    pub(super) const CONFLICT_BASE: f32 = 1.1;
}

/// Strengths of hue overlays on the editor background, `(dark, light)`: the share of the hue
/// in the mix, measured on the design's own palette.
mod tints {
    pub(super) const ACCENT_SUBTLE: (f32, f32) = (0.20, 0.12);
    pub(super) const ACCENT_SUBTLE_RAISED: (f32, f32) = (0.24, 0.12);
    pub(super) const TEXT_SELECTION: (f32, f32) = (0.38, 0.25);
    pub(super) const STATE_SUBTLE: (f32, f32) = (0.12, 0.09);
    pub(super) const DIFF_LINE: (f32, f32) = (0.12, 0.10);
    pub(super) const DIFF_GUTTER: (f32, f32) = (0.18, 0.16);
    pub(super) const DIFF_WORD: (f32, f32) = (0.26, 0.22);
    pub(super) const HUNK: (f32, f32) = (0.10, 0.08);
    pub(super) const HUNK_TEXT: f32 = 0.35;
    pub(super) const FIND: (f32, f32) = (0.16, 0.24);
    pub(super) const FIND_CURRENT: (f32, f32) = (0.26, 0.40);
    pub(super) const CONFLICT_OURS: (f32, f32) = (0.15, 0.10);
    pub(super) const CONFLICT_THEIRS: (f32, f32) = (0.12, 0.12);
    pub(super) const CHIP: (f32, f32) = (0.08, 0.06);
    pub(super) const SCRIM: (f32, f32) = (0.50, 0.20);
    pub(super) const PRIMARY_HOVER: (f32, f32) = (0.60, 0.10);
    pub(super) const PRIMARY_PRESSED: (f32, f32) = (0.10, 0.16);
    pub(super) const DANGER_HOVER: f32 = 0.06;
    pub(super) const DANGER_PRESSED: f32 = 0.10;
}

/// The colours of `palette` with diffs and states in `diffs`' hues.
pub(crate) fn colors(palette: &Palette, diffs: Diffs) -> Derived {
    Deriver {
        appearance: palette.appearance,
        adjustments: Vec::new(),
    }
    .derive(palette, diffs)
}

struct Deriver {
    appearance: Appearance,
    adjustments: Vec<Adjustment>,
}

impl Deriver {
    /// `(dark, light)` → the value for this theme's appearance.
    fn pick<T>(&self, (dark, light): (T, T)) -> T {
        match self.appearance {
            Appearance::Dark => dark,
            Appearance::Light => light,
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one exhaustive struct literal maps every token, so a new token cannot be missed"
    )]
    fn derive(mut self, p: &Palette, diffs: Diffs) -> Derived {
        let white = gpui::white();
        let black = gpui::black();
        let text = hex(p.text);
        let sheet = hex(p.sheet);
        let raised = hex(p.raised);

        // 1. Surfaces.
        let away = self.pick((black, text));
        let desk = if contrast_ratio(hex(p.desk), sheet) >= DESK_STEP {
            hex(p.desk)
        } else {
            let moved = step(sheet, away, &[sheet], DESK_STEP);
            self.note("bg_app", hex(p.desk), moved);
            moved
        };
        let inset = mix(sheet, desk, 0.5);

        // 2. Fills.
        let field = step(sheet, text, &[sheet], self.pick(steps::FIELD));
        let field_app = match self.appearance {
            Appearance::Dark => step(desk, text, &[desk], steps::FIELD_APP.0),
            Appearance::Light => step_either(desk, white, text, steps::FIELD_APP.1),
        };
        let field_raised = if contrast_ratio(field, raised) >= steps::FIELD_RAISED {
            field
        } else {
            step(raised, text, &[raised], steps::FIELD_RAISED)
        };
        let field_hover = step(field, text, &[field], steps::FIELD_HOVER);
        let field_hover_app = step(field_app, text, &[field_app], steps::FIELD_HOVER_APP);
        let field_hover_raised = step(field_raised, text, &[field_raised], steps::FIELD_HOVER);
        let card = step(sheet, text, &[sheet], steps::CARD);
        let control_selected = match self.appearance {
            Appearance::Dark => step(field, text, &[field], steps::SELECTED_SEGMENT.0),
            Appearance::Light => step_either(field, white, text, steps::SELECTED_SEGMENT.1),
        };
        let hover_app = step(desk, text, &[desk], steps::HOVER_APP);
        let hover_panel = step(sheet, text, &[sheet], steps::HOVER_PANEL);
        let hover_raised = step(raised, text, &[raised], steps::HOVER_RAISED);
        let pressed = step(sheet, text, &[sheet], steps::PRESSED);
        let sel_app = step(desk, text, &[desk], self.pick(steps::SEL_APP));
        let sel_panel = step(sheet, text, &[sheet], steps::SEL_PANEL);
        let border_subtle = step(sheet, text, &[sheet], self.pick(steps::BORDER_SUBTLE));
        let border_default = step(sheet, text, &[sheet], self.pick(steps::BORDER_DEFAULT));
        let border_strong = step(sheet, text, &[sheet], self.pick(steps::BORDER_STRONG));
        let control_border = step(sheet, text, &[sheet], self.pick(steps::CONTROL_BORDER));
        let avatar = step(sheet, text, &[sheet], steps::AVATAR);
        let conflict_base = step(sheet, text, &[sheet], steps::CONFLICT_BASE);

        // Body text against the plain surfaces first: tints below are weakened to keep it
        // readable, so they must know the text they carry.
        let plain = [
            desk,
            sheet,
            raised,
            inset,
            field,
            field_app,
            field_raised,
            field_hover,
            field_hover_app,
            field_hover_raised,
            card,
            control_selected,
            hover_app,
            hover_panel,
            hover_raised,
            pressed,
            sel_app,
            sel_panel,
            conflict_base,
        ];
        let text = self.readable("text_primary", text, &plain, TEXT);
        let syn_text_base =
            self.readable("syn_text", hex(p.syntax.text), &[sheet, inset, card], TEXT);
        // Secondary text the same way: selection and gutter tints are weakened to keep it,
        // so it never has to outshine the body text.
        let chip_fill = with_alpha(text, self.pick(tints::CHIP));
        // Where secondary text is drawn: surfaces, row hovers and selections, chips (fields
        // and controls carry body text or placeholders, not secondary text).
        let mut plain_secondary = vec![
            desk,
            sheet,
            raised,
            inset,
            card,
            hover_app,
            hover_panel,
            hover_raised,
            sel_app,
            sel_panel,
        ];
        plain_secondary.extend([desk, sheet, raised].map(|surface| over(chip_fill, surface)));
        let muted = self.readable("text_secondary", hex(p.text_muted), &plain_secondary, TEXT);

        // 3. Tints.
        let accent = hex(p.accent);
        // A selected row carries body text and secondary text.
        let selection_readers = [text, muted];
        let accent_subtle = tint_under(
            sheet,
            accent,
            self.pick(tints::ACCENT_SUBTLE),
            &selection_readers,
            TEXT,
        );
        let accent_subtle_raised = tint_under(
            raised,
            accent,
            self.pick(tints::ACCENT_SUBTLE_RAISED),
            &selection_readers,
            TEXT,
        );
        let chips = [desk, sheet, raised, accent_subtle].map(|surface| over(chip_fill, surface));
        let selection = match p.selection {
            Some(Translucent { color, alpha }) => mix(sheet, hex(color), f32::from(alpha) / 255.),
            None => mix(sheet, accent, self.pick(tints::TEXT_SELECTION)),
        };
        let text_selection = if contrast_ratio(selection, sheet) >= SELECTION_STEP {
            selection
        } else {
            let moved = step(sheet, accent, &[sheet], SELECTION_STEP);
            self.note("text_selection", selection, moved);
            moved
        };
        let (add, del) = match diffs {
            Diffs::RedGreen => (hex(p.green), hex(p.red)),
            Diffs::BlueOrange => (hex(p.blue), hex(p.orange)),
        };
        // Tints never cost the theme's own text its floor: a tint too strong for it is
        // weakened instead (dim-text themes get fainter diff fills, not brighter text).
        let readers = [text, syn_text_base];
        let tint = |hue: Hsla, strength: (f32, f32), this: &Self| {
            tint_under(sheet, hue, this.pick(strength), &readers, TEXT)
        };
        // A mark inside a fill of its own hue: `(fill, mark)`, never one colour (`tint_pair`).
        let pair = |hue: Hsla, weak: (f32, f32), strong: (f32, f32), this: &Self| {
            tint_pair(
                sheet,
                hue,
                (this.pick(weak), this.pick(strong)),
                &readers,
                TEXT,
            )
        };
        // Both diff palettes' fills: text is checked against both, so switching to the
        // colour-blind palette changes diff and state colours only.
        // Gutters carry line numbers in secondary text.
        let gutter_readers = [muted];
        let gutter = |hue: Hsla, this: &Self| {
            tint_under(
                sheet,
                hue,
                this.pick(tints::DIFF_GUTTER),
                &gutter_readers,
                TEXT,
            )
        };
        let diff_set = |add: Hsla, del: Hsla, this: &Self| {
            let (add_line, add_word) = pair(add, tints::DIFF_LINE, tints::DIFF_WORD, this);
            let (del_line, del_word) = pair(del, tints::DIFF_LINE, tints::DIFF_WORD, this);
            [
                add_line,
                gutter(add, this),
                add_word,
                del_line,
                gutter(del, this),
                del_word,
            ]
        };
        let red_green = diff_set(hex(p.green), hex(p.red), &self);
        let blue_orange = diff_set(hex(p.blue), hex(p.orange), &self);
        let [
            diff_add_bg,
            diff_add_gutter,
            diff_add_word,
            diff_del_bg,
            diff_del_gutter,
            diff_del_word,
        ] = match diffs {
            Diffs::RedGreen => red_green,
            Diffs::BlueOrange => blue_orange,
        };
        let [
            rg_add,
            rg_add_gutter,
            rg_add_word,
            rg_del,
            rg_del_gutter,
            rg_del_word,
        ] = red_green;
        let [
            bo_add,
            bo_add_gutter,
            bo_add_word,
            bo_del,
            bo_del_gutter,
            bo_del_word,
        ] = blue_orange;
        let diff_lines = [rg_add, rg_del, bo_add, bo_del];
        let diff_gutters = [rg_add_gutter, rg_del_gutter, bo_add_gutter, bo_del_gutter];
        let diff_words = [rg_add_word, rg_del_word, bo_add_word, bo_del_word];
        let success_subtle = tint(add, tints::STATE_SUBTLE, &self);
        let danger_subtle = tint(del, tints::STATE_SUBTLE, &self);
        let warning_subtle = tint(hex(p.yellow), tints::STATE_SUBTLE, &self);
        let merged_subtle = tint(hex(p.purple), tints::STATE_SUBTLE, &self);
        let diff_hunk_bg = tint(hex(p.blue), tints::HUNK, &self);
        let (find_match, find_match_current) =
            pair(hex(p.yellow), tints::FIND, tints::FIND_CURRENT, &self);
        let conflict_ours_bg = tint(hex(p.blue), tints::CONFLICT_OURS, &self);
        let conflict_theirs_bg = tint(hex(p.yellow), tints::CONFLICT_THEIRS, &self);
        let diff_empty = mix(sheet, desk, 0.4);

        // 4. Text and marks.
        let diff_fills: Vec<Hsla> = red_green.iter().chain(&blue_orange).copied().collect();
        let mut body_fills = vec![
            desk,
            sheet,
            raised,
            inset,
            field,
            field_app,
            field_raised,
            field_hover,
            field_hover_app,
            field_hover_raised,
            card,
            control_selected,
            hover_app,
            hover_panel,
            hover_raised,
            pressed,
            sel_app,
            sel_panel,
            accent_subtle,
            accent_subtle_raised,
            conflict_ours_bg,
            conflict_theirs_bg,
            conflict_base,
        ];
        body_fills.extend(diff_fills.iter().copied());
        let text_primary = self.readable("text_primary", text, &body_fills, TEXT);
        // Selected text is a highlight (3.5:1).
        let text_primary = self.readable(
            "text_primary",
            text_primary,
            &[text_selection],
            HIGHLIGHT_TEXT,
        );
        // Secondary text: metadata on every row fill, selected rows, chips and diff gutters.
        let mut secondary_fills = plain_secondary.clone();
        secondary_fills.extend([accent_subtle, accent_subtle_raised]);
        secondary_fills.extend(diff_gutters);
        secondary_fills.extend(chips.iter().copied());
        let text_secondary = self.readable("text_secondary", muted, &secondary_fills, TEXT);
        // Tertiary text: placeholders in fields, timestamps on resting rows and cards.
        let tertiary_fills = [
            desk,
            sheet,
            raised,
            field,
            field_app,
            field_raised,
            hover_panel,
            card,
        ];
        let text_tertiary =
            self.readable("text_tertiary", hex(p.text_faint), &tertiary_fills, TEXT);
        // Keep the tiers in order: where the floors pushed tertiary past secondary, the
        // secondary tier takes the tertiary colour's prominence (recorded as a move).
        let text_secondary =
            if contrast_ratio(text_tertiary, sheet) > contrast_ratio(text_secondary, sheet) {
                self.readable(
                    "text_secondary",
                    text_secondary,
                    &[sheet],
                    contrast_ratio(text_tertiary, sheet),
                )
            } else {
                text_secondary
            };
        // And where a theme's secondary text is as strong as its body text (Tokyo Night
        // Light's `foreground`), the body text takes the secondary's prominence: raising it
        // keeps every floor, where dimming the secondary could break one.
        let text_primary =
            if contrast_ratio(text_secondary, sheet) > contrast_ratio(text_primary, sheet) {
                self.readable(
                    "text_primary",
                    text_primary,
                    &[sheet],
                    contrast_ratio(text_secondary, sheet),
                )
            } else {
                text_primary
            };
        let disabled_on = [
            desk,
            sheet,
            raised,
            hover_app,
            pressed,
            field,
            field_app,
            field_raised,
        ];
        let text_disabled = step(sheet, text, &disabled_on, DISABLED);
        let icon_default = solve(
            mix(text_secondary, text_tertiary, 0.5),
            self.appearance,
            &[sheet, desk],
            MARK,
        );
        let accent_solid = self.readable("accent_solid", accent, &[sheet, field], MARK);
        let accent_focus = self.readable(
            "accent_focus",
            accent,
            &[sheet, desk, raised, field, card],
            MARK,
        );
        let accent_text = self.readable(
            "accent_text",
            hex(p.link),
            &[sheet, desk, raised, card, inset, hover_panel],
            TEXT,
        );
        let primary_bg = text_primary;
        // The primary button is the text colour, so its label moves the other way: darker on
        // dark themes, lighter on light ones. Hover and pressed steps are weakened where the
        // label would lose its floor on them.
        let primary_text = solve(
            sheet,
            self.pick((Appearance::Light, Appearance::Dark)),
            &[primary_bg],
            TEXT,
        );
        let primary_hover = match self.appearance {
            Appearance::Dark => tint_under(
                primary_bg,
                white,
                tints::PRIMARY_HOVER.0,
                &[primary_text],
                TEXT,
            ),
            Appearance::Light => tint_under(
                primary_bg,
                sheet,
                tints::PRIMARY_HOVER.1,
                &[primary_text],
                TEXT,
            ),
        };
        let primary_pressed = tint_under(
            primary_bg,
            sheet,
            self.pick(tints::PRIMARY_PRESSED),
            &[primary_text],
            TEXT,
        );
        let control_knob =
            if contrast_ratio(white, accent_solid) >= contrast_ratio(sheet, accent_solid) {
                white
            } else {
                sheet
            };

        // States: the solid colour is text on the sheet, on its own chip and on diff lines.
        let state_on = |subtle: Hsla| {
            let mut fills = vec![sheet, desk, raised, card, subtle];
            fills.extend(diff_lines);
            fills
        };
        let (success_token, danger_token) = match diffs {
            Diffs::RedGreen => ("success", "danger"),
            Diffs::BlueOrange => ("success (colour-blind)", "danger (colour-blind)"),
        };
        let success = self.readable(success_token, add, &state_on(success_subtle), TEXT);
        let danger = self.readable(danger_token, del, &state_on(danger_subtle), TEXT);
        let warning = self.readable("warning", hex(p.yellow), &state_on(warning_subtle), TEXT);
        let state_merged = self.readable(
            "state_merged",
            hex(p.purple),
            &state_on(merged_subtle),
            TEXT,
        );
        let diff_hunk_text = solve(
            mix(hex(p.blue), text_primary, tints::HUNK_TEXT),
            self.appearance,
            &[diff_hunk_bg],
            TEXT,
        );

        // Syntax: 4.5:1 on the editor, code blocks and conflict blocks; diff lines, changed
        // words, find matches and the selection are highlights (3.5:1). Default text
        // keeps 4.5:1 on every diff fill (below).
        let mut code_fills = vec![sheet, inset, card, conflict_ours_bg, conflict_theirs_bg];
        let mut highlight_fills = vec![find_match, find_match_current, text_selection];
        highlight_fills.extend(diff_lines);
        highlight_fills.extend(diff_words);
        let syntax = |this: &mut Self, token: &'static str, color: u32| {
            let color = this.readable(token, hex(color), &code_fills, TEXT);
            this.readable(token, color, &highlight_fills, HIGHLIGHT_TEXT)
        };
        let s = p.syntax;
        let syn_text = syntax(&mut self, "syn_text", s.text);
        let syn_keyword = syntax(&mut self, "syn_keyword", s.keyword);
        let syn_function = syntax(&mut self, "syn_function", s.function);
        let syn_type = syntax(&mut self, "syn_type", s.ty);
        let syn_string = syntax(&mut self, "syn_string", s.string);
        let syn_number = syntax(&mut self, "syn_number", s.number);
        let syn_constant = syntax(&mut self, "syn_constant", s.constant);
        let syn_property = syntax(&mut self, "syn_property", s.property);
        let syn_punct = syntax(&mut self, "syn_punct", s.punct);
        let syn_comment = syntax(&mut self, "syn_comment", s.comment);
        let syn_tag = syntax(&mut self, "syn_tag", s.tag);
        let syn_heading = syntax(&mut self, "syn_heading", s.heading);
        // Default text in a diff is body text: it keeps 4.5:1 on the changed words too.
        code_fills.extend(diff_fills.iter().copied());
        let syn_text = self.readable("syn_text", syn_text, &code_fills, TEXT);

        let mut lanes = [sheet; 6];
        for ((lane, token), color) in lanes.iter_mut().zip(LANES).zip(p.lanes) {
            *lane = self.readable(token, hex(color), &[sheet], MARK);
        }
        let [l1, l2, l3, l4, l5, l6] = lanes;

        let colors = Colors {
            bg_app: desk,
            bg_panel: sheet,
            bg_inset: inset,
            bg_raised: raised,
            bg_field: field,
            bg_field_app: field_app,
            bg_field_raised: field_raised,
            field_hover,
            field_hover_app,
            field_hover_raised,
            bg_card: card,
            control_selected,
            chip_fill,
            hover_app,
            hover_panel,
            hover_raised,
            pressed,
            sel_app,
            sel_panel,
            accent_subtle,
            accent_subtle_raised,
            text_selection,
            border_subtle,
            border_default,
            border_strong,
            control_border,
            text_primary,
            text_secondary,
            text_tertiary,
            text_disabled,
            icon_default,
            icon_strong: text_primary,
            accent_solid,
            accent_text,
            accent_focus,
            primary_bg,
            primary_hover,
            primary_pressed,
            primary_text,
            avatar_bg: avatar,
            control_knob,
            scrim: with_alpha(black, self.pick(tints::SCRIM)),
            success,
            success_subtle,
            danger,
            danger_subtle,
            danger_hover: shift_lightness(danger, self.appearance, tints::DANGER_HOVER),
            danger_pressed: shift_lightness(danger, self.appearance, tints::DANGER_PRESSED),
            warning,
            warning_subtle,
            state_merged,
            merged_subtle,
            state_neutral: text_secondary,
            diff_add_bg,
            diff_add_gutter,
            diff_add_word,
            diff_del_bg,
            diff_del_gutter,
            diff_del_word,
            diff_marker_add: success,
            diff_marker_del: danger,
            diff_hunk_bg,
            diff_hunk_text,
            diff_empty,
            find_match,
            find_match_current,
            conflict_ours_bg,
            conflict_theirs_bg,
            conflict_base_bg: conflict_base,
            syn_text,
            syn_keyword,
            syn_function,
            syn_type,
            syn_string,
            syn_number,
            syn_constant,
            syn_property,
            syn_punct,
            syn_comment,
            syn_tag,
            syn_heading,
            graph_lane_1: l1,
            graph_lane_2: l2,
            graph_lane_3: l3,
            graph_lane_4: l4,
            graph_lane_5: l5,
            graph_lane_6: l6,
        };
        Derived {
            colors,
            adjustments: self.adjustments,
        }
    }

    /// `color`, moved along its hue until it keeps `floor` on every one of `backgrounds`,
    /// recorded as an [`Adjustment`] of `token` when it had to move.
    fn readable(
        &mut self,
        token: &'static str,
        color: Hsla,
        backgrounds: &[Hsla],
        floor: f32,
    ) -> Hsla {
        let moved = solve(color, self.appearance, backgrounds, floor);
        if moved != color {
            self.note(token, color, moved);
        }
        moved
    }

    /// Records that `token`'s palette colour `from` became `to`. A token moved twice (body
    /// text, then highlights) keeps its first `from`.
    fn note(&mut self, token: &'static str, from: Hsla, to: Hsla) {
        if same_on_screen(from, to) {
            return;
        }
        if let Some(earlier) = self.adjustments.iter_mut().find(|a| a.token == token) {
            earlier.to = to;
        } else {
            self.adjustments.push(Adjustment { token, from, to });
        }
    }
}

/// The lowest contrast `color` has with any of `backgrounds`.
fn min_contrast(color: Hsla, backgrounds: &[Hsla]) -> f32 {
    backgrounds
        .iter()
        .map(|&background| contrast_ratio(color, background))
        .fold(f32::INFINITY, f32::min)
}

/// `color` unchanged if it keeps `floor` on every background; otherwise the nearest lightness
/// of its hue and saturation that does: lighter on dark themes, darker on light ones. When
/// even white or black misses the floor (backgrounds of both kinds), the extreme is returned.
fn solve(color: Hsla, appearance: Appearance, backgrounds: &[Hsla], floor: f32) -> Hsla {
    if min_contrast(color, backgrounds) >= floor {
        return color;
    }
    let at = |l: f32| hsla(color.h, color.s, l, color.a);
    let (mut passing, mut failing) = match appearance {
        Appearance::Dark => (1., color.l),
        Appearance::Light => (0., color.l),
    };
    // Halving 24 times resolves lightness far below one step of 8-bit colour.
    for _ in 0..24 {
        let middle = f32::midpoint(passing, failing);
        if min_contrast(at(middle), backgrounds) >= floor {
            passing = middle;
        } else {
            failing = middle;
        }
    }
    at(passing)
}

/// The mix of `base` towards `toward` that first keeps `ratio` on every one of `against`
/// (usually just `base`): a fill one visible step off its surface. `toward` itself when no
/// mix reaches the ratio.
fn step(base: Hsla, toward: Hsla, against: &[Hsla], ratio: f32) -> Hsla {
    if min_contrast(toward, against) < ratio {
        return toward;
    }
    let (mut low, mut high) = (0_f32, 1_f32);
    for _ in 0..24 {
        let middle = f32::midpoint(low, high);
        if min_contrast(mix(base, toward, middle), against) >= ratio {
            high = middle;
        } else {
            low = middle;
        }
    }
    mix(base, toward, high)
}

/// [`step`] towards `preferred` when it can reach `ratio`, else towards `fallback`.
fn step_either(base: Hsla, preferred: Hsla, fallback: Hsla, ratio: f32) -> Hsla {
    if contrast_ratio(preferred, base) >= ratio {
        step(base, preferred, &[base], ratio)
    } else {
        step(base, fallback, &[base], ratio)
    }
}

/// `mix(base, hue, strength)`, weakened as little as needed for every one of `readers` to keep
/// `floor` on it.
fn tint_under(base: Hsla, hue: Hsla, strength: f32, readers: &[Hsla], floor: f32) -> Hsla {
    mix(
        base,
        hue,
        readable_amount(base, hue, strength, readers, floor),
    )
}

/// Two overlays of one hue where the stronger marks a part of the weaker (a changed word in
/// its changed line, the current find match among the matches), as `(weak, strong)`.
///
/// The stronger is weakened as [`tint_under`] weakens it; the weaker then keeps its design
/// share of what the stronger got (`weak / strong` of it). Weakening each alone would cap
/// both at the same strength in a theme whose text leaves little room (Solarized), and the
/// mark would vanish into the fill around it.
fn tint_pair(
    base: Hsla,
    hue: Hsla,
    (weak, strong): (f32, f32),
    readers: &[Hsla],
    floor: f32,
) -> (Hsla, Hsla) {
    let strong_amount = readable_amount(base, hue, strong, readers, floor);
    let share = if strong > 0. { weak / strong } else { 1. };
    let weak_amount = readable_amount(base, hue, weak.min(strong_amount * share), readers, floor);
    (mix(base, hue, weak_amount), mix(base, hue, strong_amount))
}

/// The share of `hue` in [`tint_under`]'s mix: `strength`, or less, as little as needed for
/// every one of `readers` to keep `floor` on it.
fn readable_amount(base: Hsla, hue: Hsla, strength: f32, readers: &[Hsla], floor: f32) -> f32 {
    let passes = |amount: f32| {
        let fill = mix(base, hue, amount);
        readers
            .iter()
            .all(|&reader| contrast_ratio(reader, fill) >= floor)
    };
    if passes(strength) {
        return strength;
    }
    let (mut low, mut high) = (0_f32, strength);
    for _ in 0..24 {
        let middle = f32::midpoint(low, high);
        if passes(middle) {
            low = middle;
        } else {
            high = middle;
        }
    }
    low
}

/// Whether two colours are the same 8-bit sRGB colour: a move smaller than one step of
/// the screen's colour is not an adjustment anyone could see.
pub(super) fn same_on_screen(a: Hsla, b: Hsla) -> bool {
    let (a, b) = (Rgba::from(a), Rgba::from(b));
    let byte = |v: f32| (v * 255.).round();
    let same = |x: f32, y: f32| (byte(x) - byte(y)).abs() < 0.5;
    same(a.r, b.r) && same(a.g, b.g) && same(a.b, b.b)
}

/// `amount` of `b` mixed into `a` in sRGB, the way an alpha overlay draws (0 is `a`).
fn mix(a: Hsla, b: Hsla, amount: f32) -> Hsla {
    over(with_alpha(b, amount), a)
}

/// `top`, possibly translucent, painted over the opaque `under`.
pub(crate) fn over(top: Hsla, under: Hsla) -> Hsla {
    let (t, u) = (Rgba::from(top), Rgba::from(under));
    let blend = |a: f32, b: f32| a * t.a + b * (1. - t.a);
    Rgba {
        r: blend(t.r, u.r),
        g: blend(t.g, u.g),
        b: blend(t.b, u.b),
        a: 1.,
    }
    .into()
}

fn with_alpha(color: Hsla, alpha: f32) -> Hsla {
    Hsla { a: alpha, ..color }
}
