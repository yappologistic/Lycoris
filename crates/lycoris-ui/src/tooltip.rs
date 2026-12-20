//! Tooltips.

use gpui::{
    AnyView, App, AppContext as _, Context, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Window, div,
};
use lycoris_theme::{ActiveTheme, Elevation, metrics};

use crate::StyledExt;

/// A tooltip: short text and an optional shortcut after two spaces, on a level-1 surface.
///
/// Attach it to any element with an id: `.tooltip(Tooltip::builder("Show graph",
/// Some("G".into())))`. GPUI shows it after 500 ms of hover and hides it when the pointer
/// leaves. Use it only for icon-only controls, truncated text, relative times and SHAs.
#[derive(Clone, Debug)]
pub struct Tooltip {
    text: SharedString,
    shortcut: Option<SharedString>,
}

impl Tooltip {
    /// A tooltip reading `text`, followed by `shortcut` (written like "Ctrl+Shift+P") when
    /// there is one.
    pub fn new(text: impl Into<SharedString>, shortcut: Option<SharedString>) -> Self {
        Self {
            text: text.into(),
            shortcut,
        }
    }

    /// A builder for GPUI's `.tooltip(..)`.
    pub fn builder(
        text: impl Into<SharedString>,
        shortcut: Option<SharedString>,
    ) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
        Self::new(text, shortcut).into_builder()
    }

    /// This tooltip as a builder for GPUI's `.tooltip(..)`.
    pub fn into_builder(self) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
        move |_, cx| cx.new(|_| self.clone()).into()
    }
}

impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let text = self.text.clone();
        div()
            // Tests find a tooltip by what it says.
            .debug_selector(move || format!("tooltip {text}"))
            .flex()
            .gap_2()
            .max_w(metrics::TOOLTIP_MAX_WIDTH)
            .mt(metrics::TOOLTIP_OFFSET)
            .py_1p5()
            .px_2()
            .rounded(metrics::RADIUS_LG)
            // A raised fill and shadow lift it; no outline.
            .bg(colors.bg_raised)
            .shadow(Elevation::Level1.shadow(theme.appearance))
            .font_family(theme.typography.ui_family.clone())
            .type_style(theme.typography.sm())
            .text_color(colors.text_primary)
            .child(self.text.clone())
            .children(self.shortcut.clone().map(|shortcut| {
                div()
                    .flex_none()
                    .text_color(colors.text_secondary)
                    .child(shortcut)
            }))
    }
}
