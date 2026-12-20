//! Sidebar navigation rows.

use std::fmt;

use gpui::{
    App, ClickEvent, ElementId, Hsla, InteractiveElement, IntoElement, ParentElement, RenderOnce,
    SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::FluentBuilder,
};
use lycoris_assets::IconName;
use lycoris_theme::{ActiveTheme, Colors, Typography, metrics};

use crate::{Icon, StyledExt, Tooltip};

type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

/// The hover group of a row, so its count can follow the hover fill.
const NAV_ROW_GROUP: &str = "lycoris-nav-row";

/// A sidebar destination: icon and label, neutral selection fill when selected, and an
/// optional trailing count ("Changes 12").
///
/// The count is a plain tertiary number, right-aligned, stepping up to `text.secondary` on
/// the selected or hovered row where tertiary would be too faint on the fill;
/// [`NavRow::alert`] puts a 6 px danger dot before it for a state that needs attention (04
/// rule 48). In the collapsed sidebar rail, [`NavRow::rail`] draws only the icon in a 28 px
/// square and moves the label into a tooltip; the count is left out there, and only the
/// attention dot remains (a plain count is not worth a dot).
#[derive(IntoElement)]
pub struct NavRow {
    id: ElementId,
    icon: IconName,
    label: SharedString,
    selected: bool,
    rail: bool,
    count: Option<usize>,
    alert: bool,
    on_click: Option<ClickHandler>,
}

impl NavRow {
    /// A row for the destination `label`.
    pub fn new(id: impl Into<ElementId>, icon: IconName, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            icon,
            label: label.into(),
            selected: false,
            rail: false,
            count: None,
            alert: false,
            on_click: None,
        }
    }

    /// Marks the row as the current destination.
    #[must_use]
    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    /// Draws the row for the collapsed sidebar rail: icon only, label in a tooltip.
    #[must_use]
    pub fn rail(mut self, rail: bool) -> Self {
        self.rail = rail;
        self
    }

    /// Shows `count` at the row's end; nothing for `None` or zero.
    #[must_use]
    pub fn count(mut self, count: Option<usize>) -> Self {
        self.count = count.filter(|&count| count > 0);
        self
    }

    /// Marks the count as needing attention (conflicts, a failing check) with a danger dot.
    #[must_use]
    pub fn alert(mut self, alert: bool) -> Self {
        self.alert = alert;
        self
    }

    /// Runs `handler` when the row is clicked.
    #[must_use]
    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }
}

impl fmt::Debug for NavRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NavRow")
            .field("id", &self.id)
            .field("label", &self.label)
            .field("selected", &self.selected)
            .field("rail", &self.rail)
            .field("count", &self.count)
            .field("alert", &self.alert)
            .finish_non_exhaustive()
    }
}

impl RenderOnce for NavRow {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let (text, icon) = if self.selected {
            (colors.text_primary, colors.icon_strong)
        } else {
            (colors.text_secondary, colors.icon_default)
        };
        let dot = |color| {
            div()
                .flex_none()
                .size(metrics::STATUS_DOT)
                .rounded_full()
                .bg(color)
        };
        let (count_color, count_hover) = count_colors(&colors, self.selected);
        let attention = self.alert && self.count.is_some();
        div()
            .id(self.id)
            .group(NAV_ROW_GROUP)
            .flex()
            .flex_none()
            .items_center()
            .h(cx.theme().list_row_height())
            .rounded(metrics::RADIUS_MD)
            .when(self.selected, |row| row.bg(colors.sel_app))
            .when(!self.selected, |row| {
                row.hover(move |style| style.bg(colors.hover_app))
            })
            .child(Icon::new(self.icon).color(icon))
            .map(|row| {
                if self.rail {
                    row.relative()
                        .justify_center()
                        .w(cx.theme().list_row_height())
                        .tooltip(Tooltip::builder(self.label, None))
                        .when(attention, |row| {
                            row.child(dot(colors.danger).absolute().top_1().right_1())
                        })
                } else {
                    row.gap_2()
                        .px_2()
                        .type_style(theme.typography.md())
                        .text_color(text)
                        .child(div().flex_1().min_w_0().truncate().child(self.label))
                        .when_some(self.count, |row, count| {
                            row.child(
                                div()
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .gap_1p5()
                                    .when(self.alert, |count| count.child(dot(colors.danger)))
                                    .child(
                                        div()
                                            .type_style(theme.typography.sm())
                                            .font_features(Typography::tabular_features())
                                            .text_color(count_color)
                                            .group_hover(NAV_ROW_GROUP, move |style| {
                                                style.text_color(count_hover)
                                            })
                                            .child(crate::numbers::count(count as u64, cx)),
                                    ),
                            )
                        })
                }
            })
            .when_some(self.on_click, |row, handler| row.on_click(handler))
    }
}

/// The count's colour at rest and under the pointer. Tertiary falls below 4.5:1 on the
/// sidebar's selection and hover fills (4.05 and 4.2 in light), so the count steps up to
/// `text.secondary` there, as list rows do with their secondary text.
fn count_colors(colors: &Colors, selected: bool) -> (Hsla, Hsla) {
    if selected {
        (colors.text_secondary, colors.text_secondary)
    } else {
        (colors.meta_text_on(&[colors.bg_app]), colors.text_secondary)
    }
}

/// A sidebar group label ("Repository", "GitHub").
#[derive(Clone, Debug, IntoElement)]
pub struct NavLabel {
    label: SharedString,
}

impl NavLabel {
    /// A label reading `label`.
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
        }
    }
}

impl RenderOnce for NavLabel {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .flex()
            .flex_none()
            .items_center()
            .h(cx.theme().list_row_height())
            .px_2()
            .type_style(theme.typography.sm_medium())
            .text_color(theme.colors.text_tertiary)
            .child(self.label)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_step_up_on_the_selected_and_hovered_row() {
        for colors in [Colors::dark(), Colors::light()] {
            assert_eq!(
                count_colors(&colors, false),
                (colors.text_tertiary, colors.text_secondary)
            );
            assert_eq!(
                count_colors(&colors, true),
                (colors.text_secondary, colors.text_secondary)
            );
        }
    }
}
