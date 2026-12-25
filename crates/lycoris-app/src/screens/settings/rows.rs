//! The building blocks of a settings page: section headings, rows with a label, a
//! hint and a right-aligned control, and the − value + stepper.
//!
//! A page is a list of [`Item`]s, so the Ctrl+F search can filter rows of every page with
//! one rule ([`filter`]): a row matches on its label, hint and keywords, and a section stays
//! when one of its rows matches.

use gpui::{
    AnyElement, App, ElementId, InteractiveElement as _, IntoElement, ParentElement as _,
    RenderOnce, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{HoverFill as _, StyledExt as _};

/// One entry of a settings page.
pub(crate) enum Item {
    /// A section heading ("Fonts").
    Section(&'static str),
    /// A setting: label and hint on the left, the control on the right.
    Row(Row),
    /// Anything else (the theme thumbnails, the account list), found by its keywords.
    Block {
        /// Words the search matches.
        keywords: &'static str,
        /// What is drawn.
        element: AnyElement,
    },
}

/// A setting row.
pub(crate) struct Row {
    /// The row's id, also its debug selector in tests (`settings-row-<id>`, and
    /// `settings-control-<id>` for its control).
    pub(crate) id: &'static str,
    /// "Interface font".
    pub(crate) label: SharedString,
    /// "Any installed font, or the bundled Inter".
    pub(crate) hint: Option<SharedString>,
    /// Other words the search matches ("typeface").
    pub(crate) keywords: &'static str,
    /// The control at the right.
    pub(crate) control: AnyElement,
    /// Whether the row depends on the row above it (an event under "Show desktop
    /// notifications"): drawn indented, so it reads as part of that setting.
    pub(crate) nested: bool,
}

impl Row {
    /// A row labelled `label` with `control`.
    pub(crate) fn new(
        id: &'static str,
        label: impl Into<SharedString>,
        control: impl IntoElement,
    ) -> Row {
        Row {
            id,
            label: label.into(),
            hint: None,
            keywords: "",
            control: control.into_any_element(),
            nested: false,
        }
    }

    /// Indents the row under the setting it depends on.
    pub(crate) fn nested(mut self) -> Row {
        self.nested = true;
        self
    }

    /// Adds the hint under the label.
    pub(crate) fn hint(mut self, hint: impl Into<SharedString>) -> Row {
        self.hint = Some(hint.into());
        self
    }

    /// Adds words the search matches.
    pub(crate) fn keywords(mut self, keywords: &'static str) -> Row {
        self.keywords = keywords;
        self
    }

    fn matches(&self, query: &str) -> bool {
        contains(&self.label, query)
            || self.hint.as_ref().is_some_and(|hint| contains(hint, query))
            || contains(self.keywords, query)
    }
}

impl From<Row> for Item {
    fn from(row: Row) -> Item {
        Item::Row(row)
    }
}

/// Whether `text` contains `query`, ignoring case. `query` is already lowercase.
fn contains(text: &str, query: &str) -> bool {
    text.to_lowercase().contains(query)
}

/// The items of a page that match `query` (trimmed, any case): matching rows and blocks,
/// each under the section it belongs to. An empty query keeps everything.
pub(crate) fn filter(items: Vec<Item>, query: &str) -> Vec<Item> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return items;
    }
    let mut kept = Vec::new();
    let mut section: Option<&'static str> = None;
    for item in items {
        let matches = match &item {
            Item::Section(title) => {
                section = Some(title);
                continue;
            }
            Item::Row(row) => row.matches(&query),
            Item::Block { keywords, .. } => contains(keywords, &query),
        };
        if matches {
            if let Some(title) = section.take() {
                kept.push(Item::Section(title));
            }
            kept.push(item);
        }
    }
    kept
}

/// Draws a page's items: sections with their top margin, rows with a hairline between them.
pub(crate) fn render_items(items: Vec<Item>, cx: &App) -> Vec<AnyElement> {
    let theme = cx.theme();
    let colors = theme.colors;
    let typography = theme.typography.clone();
    let mut elements = Vec::with_capacity(items.len());
    // A divider separates consecutive rows, not a row from the heading above it.
    let mut previous_was_row = false;
    for item in items {
        match item {
            Item::Section(title) => {
                elements.push(
                    div()
                        .pt_6()
                        .pb_2()
                        .type_style(typography.md_medium())
                        .text_color(colors.text_primary)
                        .child(title)
                        .into_any_element(),
                );
                previous_was_row = false;
            }
            Item::Row(row) => {
                elements.push(
                    div()
                        .id(ElementId::Name(format!("settings-row-{}", row.id).into()))
                        .debug_selector(move || format!("settings-row-{}", row.id))
                        .flex()
                        .items_center()
                        .gap_4()
                        .min_h(metrics::SETTINGS_ROW_MIN_HEIGHT)
                        .py_2()
                        .when(row.nested, gpui::Styled::ml_6)
                        .when(previous_was_row, |row| {
                            row.border_t(metrics::HAIRLINE)
                                .border_color(colors.border_subtle)
                        })
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .type_style(typography.md())
                                        .text_color(colors.text_primary)
                                        .child(row.label),
                                )
                                .when_some(row.hint, |label, hint| {
                                    label.child(
                                        div()
                                            .type_style(typography.sm())
                                            .text_color(colors.text_tertiary)
                                            .child(hint),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .debug_selector(move || format!("settings-control-{}", row.id))
                                .flex()
                                .flex_none()
                                .items_center()
                                .child(row.control),
                        )
                        .into_any_element(),
                );
                previous_was_row = true;
            }
            Item::Block { element, .. } => {
                elements.push(element);
                previous_was_row = false;
            }
        }
    }
    elements
}

/// What a stepper runs with −1 or +1.
type StepHandler = Box<dyn Fn(i32, &mut Window, &mut App)>;

/// The − value + control for a number setting.
#[derive(IntoElement)]
pub(crate) struct Stepper {
    id: SharedString,
    value: SharedString,
    can_decrease: bool,
    can_increase: bool,
    on_step: StepHandler,
}

impl Stepper {
    /// A stepper showing `value`; `on_step` gets −1 or +1.
    pub(crate) fn new(
        id: impl Into<SharedString>,
        value: impl Into<SharedString>,
        on_step: impl Fn(i32, &mut Window, &mut App) + 'static,
    ) -> Stepper {
        Stepper {
            id: id.into(),
            value: value.into(),
            can_decrease: true,
            can_increase: true,
            on_step: Box::new(on_step),
        }
    }

    /// Disables − at the bottom of the range and + at the top.
    pub(crate) fn limits(mut self, can_decrease: bool, can_increase: bool) -> Stepper {
        self.can_decrease = can_decrease;
        self.can_increase = can_increase;
        self
    }
}

impl RenderOnce for Stepper {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let on_step = std::rc::Rc::new(self.on_step);
        let button = |delta: i32, label: &'static str, enabled: bool| {
            let on_step = on_step.clone();
            div()
                .id(ElementId::Name(format!("{}-{label}", self.id).into()))
                .debug_selector({
                    let id = self.id.clone();
                    move || format!("{id}-{label}")
                })
                .flex()
                .items_center()
                .justify_center()
                .size(metrics::CONTROL_HEIGHT)
                .text_color(if enabled {
                    colors.text_secondary
                } else {
                    colors.text_disabled
                })
                .hover_fill(enabled.then_some(colors.field_hover))
                .when(enabled, |button| {
                    button
                        .cursor_pointer()
                        .on_click(move |_, window, cx| on_step(delta, window, cx))
                })
                .child(label)
        };
        div()
            .flex()
            .items_center()
            .h(metrics::CONTROL_HEIGHT)
            .rounded(metrics::RADIUS_MD)
            // One filled control, no outline or inner rules.
            .bg(colors.bg_field)
            .overflow_hidden()
            .type_style(typography.md())
            .child(button(-1, "−", self.can_decrease))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .h_full()
                    .w(metrics::STEPPER_VALUE_WIDTH)
                    .font_features(lycoris_theme::Typography::tabular_features())
                    .text_color(colors.text_primary)
                    .child(self.value),
            )
            .child(button(1, "+", self.can_increase))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &'static str, label: &'static str) -> Item {
        Row::new(id, label, div()).into()
    }

    fn labels(items: &[Item]) -> Vec<String> {
        items
            .iter()
            .map(|item| match item {
                Item::Section(title) => format!("# {title}"),
                Item::Row(row) => row.label.to_string(),
                Item::Block { keywords, .. } => format!("[{keywords}]"),
            })
            .collect()
    }

    fn page() -> Vec<Item> {
        vec![
            Item::Section("Fonts"),
            row("ui-font", "Interface font"),
            Row::new("code-font", "Code font", div())
                .hint("Diffs, commit hashes and logs")
                .into(),
            Item::Section("Diffs"),
            Row::new("wrap", "Wrap lines", div())
                .keywords("soft wrap")
                .into(),
            Item::Block {
                keywords: "theme dark light",
                element: div().into_any_element(),
            },
        ]
    }

    #[test]
    fn empty_query_keeps_every_item() {
        assert_eq!(filter(page(), "  ").len(), 6);
    }

    #[test]
    fn rows_match_label_hint_and_keywords_under_their_section() {
        assert_eq!(
            labels(&filter(page(), "FONT")),
            ["# Fonts", "Interface font", "Code font"]
        );
        assert_eq!(labels(&filter(page(), "hashes")), ["# Fonts", "Code font"]);
        assert_eq!(labels(&filter(page(), "soft")), ["# Diffs", "Wrap lines"]);
        assert_eq!(
            labels(&filter(page(), "dark")),
            ["# Diffs", "[theme dark light]"]
        );
        assert!(filter(page(), "nothing like this").is_empty());
    }
}
