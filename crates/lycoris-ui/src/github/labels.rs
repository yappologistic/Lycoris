//! GitHub labels: [`LabelChip`] for one, [`LabelChips`] for a row's few with "+N" for the
//! rest.

use gpui::{
    App, Hsla, IntoElement, ParentElement as _, RenderOnce, Rgba, SharedString, Styled as _,
    Window, div, rgb,
};
use lycoris_theme::{ActiveTheme as _, Colors, Typography, metrics};

use crate::StyledExt as _;

/// The contrast below which a label's dot gets a hairline ring, so a white label stays visible
/// on the light sheet and a near-black one on the dark sheet. Well under the 3:1 of
/// non-text UI parts: only colours that nearly vanish need the ring.
const DOT_RING_CONTRAST: f32 = 1.4;

/// The colour of a GitHub label from its hex code as the API sends it (`"d73a4a"`, with or
/// without `#`). `None` for anything else, which [`LabelChip`] draws with the neutral state
/// colour.
pub fn label_color(hex: &str) -> Option<Hsla> {
    let digits = hex.strip_prefix('#').unwrap_or(hex);
    if digits.len() != 6 || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(digits, 16)
        .ok()
        .map(|value| rgb(value).into())
}

/// A GitHub label: its name in a neutral outlined chip, with an 8 px dot in the label's own
/// colour. The label colour never fills the chip. A colour that would vanish on the
/// panel gets a hairline ring around its dot.
#[derive(Clone, Debug, IntoElement)]
pub struct LabelChip {
    name: SharedString,
    color: Option<Hsla>,
}

impl LabelChip {
    /// The label `name` whose GitHub colour is `hex` (see [`label_color`]).
    pub fn new(name: impl Into<SharedString>, hex: &str) -> Self {
        Self {
            name: name.into(),
            color: label_color(hex),
        }
    }

    /// The label's name.
    pub fn name(&self) -> &SharedString {
        &self.name
    }
}

impl RenderOnce for LabelChip {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let dot_color = self.color.unwrap_or(colors.state_neutral);
        let ring = needs_ring(dot_color, &colors);
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1p5()
            .h(metrics::LABEL_HEIGHT)
            .px_1p5()
            .rounded(metrics::RADIUS_SM)
            .bg(colors.chip_fill)
            .type_style(theme.typography.sm())
            .text_color(colors.text_secondary)
            .whitespace_nowrap()
            .child({
                let dot = div()
                    .flex_none()
                    .size(metrics::LABEL_DOT)
                    .rounded_full()
                    .bg(dot_color);
                if ring {
                    dot.border(metrics::HAIRLINE)
                        .border_color(colors.border_strong)
                } else {
                    dot
                }
            })
            .child(self.name)
    }
}

/// A row's labels: the first few as [`LabelChip`]s, then "+N" for the others (at most
/// two in a list row).
#[derive(Clone, Debug, IntoElement)]
pub struct LabelChips {
    labels: Vec<LabelChip>,
    max: usize,
    total: usize,
}

impl LabelChips {
    /// Shows `labels` in order, two at most.
    pub fn new(labels: impl IntoIterator<Item = LabelChip>) -> Self {
        let labels: Vec<LabelChip> = labels.into_iter().collect();
        Self {
            total: labels.len(),
            labels,
            max: 2,
        }
    }

    /// Shows at most `max` chips before the "+N". With `0` the labels collapse to their count
    /// ("3 labels"), for a row too narrow to give them room before its title.
    #[must_use]
    pub fn max(mut self, max: usize) -> Self {
        self.max = max;
        self
    }

    /// Counts `total` labels in all when the chips given are only the first few (a list query
    /// fetches ten), so the "+N" covers the ones never fetched too.
    #[must_use]
    pub fn total(mut self, total: usize) -> Self {
        self.total = total.max(self.labels.len());
        self
    }

    /// How many labels the "+N" stands for.
    pub fn hidden(&self) -> usize {
        self.total.saturating_sub(self.labels.len().min(self.max))
    }

    /// The words after the chips: "+N" for the labels not shown, or "N labels" when none is
    /// shown; nothing when every label has its chip.
    pub fn rest_text(&self) -> Option<String> {
        let hidden = self.hidden();
        match (hidden, self.max) {
            (0, _) => None,
            (1, 0) => Some("1 label".to_owned()),
            (count, 0) => Some(format!("{count} labels")),
            (count, _) => Some(format!("+{count}")),
        }
    }
}

impl RenderOnce for LabelChips {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let rest = self.rest_text();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .children(self.labels.into_iter().take(self.max))
            .children(rest.map(|rest| {
                div()
                    .type_style(theme.typography.sm())
                    .font_features(Typography::tabular_features())
                    .text_color(theme.colors.text_tertiary)
                    .child(SharedString::from(rest))
            }))
    }
}

/// Whether a dot of `color` needs a ring to stand out from the panels chips sit on.
fn needs_ring(color: Hsla, colors: &Colors) -> bool {
    contrast(color, colors.bg_panel) < DOT_RING_CONTRAST
}

/// The WCAG 2.x contrast ratio of two opaque colours.
fn contrast(a: Hsla, b: Hsla) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    let (light, dark) = if a > b { (a, b) } else { (b, a) };
    (light + 0.05) / (dark + 0.05)
}

/// The relative luminance of an sRGB colour (WCAG 2.x).
fn luminance(color: Hsla) -> f32 {
    let rgba = Rgba::from(color);
    let linear = |channel: f32| {
        if channel <= 0.040_45 {
            channel / 12.92
        } else {
            ((channel + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(rgba.r) + 0.7152 * linear(rgba.g) + 0.0722 * linear(rgba.b)
}

#[cfg(test)]
mod tests {
    use lycoris_theme::Appearance;

    use super::*;

    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "channels are in 0..=1, so the rounded byte fits"
    )]
    fn rgb_of(color: Hsla) -> (u8, u8, u8) {
        let rgba = Rgba::from(color);
        let byte = |channel: f32| (channel * 255.).round() as u8;
        (byte(rgba.r), byte(rgba.g), byte(rgba.b))
    }

    #[test]
    fn label_colours_parse_as_github_sends_them() {
        assert_eq!(label_color("d73a4a").map(rgb_of), Some((0xd7, 0x3a, 0x4a)));
        assert_eq!(label_color("#0E8A16").map(rgb_of), Some((0x0e, 0x8a, 0x16)));
        assert_eq!(label_color("ffffff").map(rgb_of), Some((0xff, 0xff, 0xff)));
    }

    #[test]
    fn malformed_colours_are_rejected() {
        for bad in ["", "fff", "#12345", "1234567", "zzzzzz", "12 456", "+12345"] {
            assert_eq!(label_color(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn only_colours_that_vanish_on_the_panel_get_a_ring() {
        let light = Colors::for_appearance(Appearance::Light);
        let dark = Colors::for_appearance(Appearance::Dark);
        let color = |hex| label_color(hex).unwrap();
        assert!(needs_ring(color("ffffff"), &light));
        assert!(needs_ring(color("fef2c0"), &light));
        assert!(!needs_ring(color("ffffff"), &dark));
        assert!(needs_ring(color("111111"), &dark));
        assert!(!needs_ring(color("111111"), &light));
        assert!(!needs_ring(color("d73a4a"), &light));
        assert!(!needs_ring(color("d73a4a"), &dark));
    }

    #[test]
    fn chips_beyond_the_maximum_fold_into_a_count() {
        let labels = |n: usize| (0..n).map(|i| LabelChip::new(format!("l{i}"), "d73a4a"));
        assert_eq!(LabelChips::new(labels(5)).hidden(), 3);
        assert_eq!(LabelChips::new(labels(2)).hidden(), 0);
        assert_eq!(LabelChips::new(labels(5)).max(4).hidden(), 1);
        assert_eq!(LabelChips::new(labels(10)).total(12).hidden(), 10);
        assert_eq!(LabelChips::new(labels(1)).total(0).hidden(), 0);
        assert_eq!(
            LabelChips::new(labels(5)).rest_text().as_deref(),
            Some("+3")
        );
        assert_eq!(LabelChips::new(labels(2)).rest_text(), None);
    }

    #[test]
    fn a_narrow_row_collapses_its_labels_to_their_count() {
        let labels = |n: usize| (0..n).map(|i| LabelChip::new(format!("l{i}"), "d73a4a"));
        assert_eq!(LabelChips::new(labels(3)).max(0).hidden(), 3);
        assert_eq!(
            LabelChips::new(labels(3)).max(0).rest_text().as_deref(),
            Some("3 labels")
        );
        assert_eq!(
            LabelChips::new(labels(1)).max(0).rest_text().as_deref(),
            Some("1 label")
        );
        assert_eq!(LabelChips::new(labels(0)).max(0).rest_text(), None);
    }
}
