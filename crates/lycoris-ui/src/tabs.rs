//! Underline tabs.

use std::{fmt, rc::Rc};

use gpui::{
    App, ElementId, InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Pixels,
    RenderOnce, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};
use lycoris_theme::{ActiveTheme as _, Typography, metrics};

use crate::{
    Interaction, StyledExt as _,
    interaction::{component_focus, focus_ring, is_focus_visible},
};

type SelectHandler = Rc<dyn Fn(usize, &mut Window, &mut App) + 'static>;

/// A row of tabs over a divider (Conversation, Commits, Files, Checks), each with an optional
/// count. The selected tab is marked by a neutral underline, never the accent. ← and → move
/// the selection while the strip has focus.
#[derive(IntoElement)]
pub struct Tabs {
    id: ElementId,
    items: Vec<(SharedString, Option<usize>)>,
    selected: usize,
    own_divider: bool,
    interaction: Option<Interaction>,
    on_select: Option<SelectHandler>,
}

impl Tabs {
    /// An empty strip; add tabs with [`Tabs::tab`].
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            items: Vec::new(),
            selected: 0,
            own_divider: true,
            interaction: None,
            on_select: None,
        }
    }

    /// Adds a tab labelled `label`, with `count` after it when there is one.
    #[must_use]
    pub fn tab(mut self, label: impl Into<SharedString>, count: Option<usize>) -> Self {
        self.items.push((label.into(), count));
        self
    }

    /// Selects the tab at `index`.
    #[must_use]
    pub fn selected(mut self, index: usize) -> Self {
        self.selected = index;
        self
    }

    /// For a strip whose host draws the divider right under it (a toolbar's full-width
    /// line, a header's hairline across the window): the strip draws none of its own, which
    /// would double the host's line under the tabs, and the selected underline sits on the
    /// host's line instead.
    #[must_use]
    pub fn on_host_divider(mut self) -> Self {
        self.own_divider = false;
        self
    }

    /// Forces an interaction look.
    #[must_use]
    pub fn interaction(mut self, interaction: Option<Interaction>) -> Self {
        self.interaction = interaction;
        self
    }

    /// Runs `handler` with the index of the tab chosen by a click or an arrow key.
    #[must_use]
    pub fn on_select(mut self, handler: impl Fn(usize, &mut Window, &mut App) + 'static) -> Self {
        self.on_select = Some(Rc::new(handler));
        self
    }
}

impl fmt::Debug for Tabs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tabs")
            .field("id", &self.id)
            .field("items", &self.items)
            .field("selected", &self.selected)
            .finish_non_exhaustive()
    }
}

impl RenderOnce for Tabs {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus = component_focus(&self.id, window, cx);
        let theme = cx.theme();
        let colors = theme.colors;
        // A strip nobody can switch is not a Tab stop and never shows a ring.
        let selectable = self.on_select.is_some();
        let ring = selectable
            && (self.interaction == Some(Interaction::FocusVisible)
                || is_focus_visible(&focus, window));
        let count = self.items.len();
        let selected = self.selected;

        div()
            .id(self.id.clone())
            .relative()
            .flex()
            .flex_none()
            .items_stretch()
            .gap_5()
            .h(metrics::TAB_HEIGHT)
            .when(self.own_divider, |strip| {
                strip
                    .border_b(metrics::HAIRLINE)
                    .border_color(colors.border_subtle)
            })
            .when_some(self.on_select.clone(), |strip, handler| {
                strip
                    .track_focus(&focus)
                    .on_key_down(move |event: &KeyDownEvent, window, cx| {
                        let next = match event.keystroke.key.as_str() {
                            "left" => selected.checked_sub(1),
                            "right" => Some(selected + 1).filter(|&next| next < count),
                            _ => return,
                        };
                        cx.stop_propagation();
                        if let Some(next) = next {
                            handler(next, window, cx);
                        }
                    })
            })
            .children(
                self.items
                    .into_iter()
                    .enumerate()
                    .map(|(index, (label, count))| {
                        let is_selected = index == selected;
                        let handler = self.on_select.clone();
                        div()
                            .id((self.id.clone(), format!("tab-{index}")))
                            .relative()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .type_style(theme.typography.md_medium())
                            .text_color(if is_selected {
                                colors.text_primary
                            } else {
                                colors.text_secondary
                            })
                            .whitespace_nowrap()
                            .when(!is_selected, |tab| {
                                tab.hover(move |style| style.text_color(colors.text_primary))
                            })
                            .child(label.clone())
                            .children(count.map(|count| {
                                // The selector carries the count as it is drawn.
                                let count =
                                    SharedString::from(crate::numbers::count(count as u64, cx));
                                let drawn = count.clone();
                                div()
                                    .debug_selector(move || format!("tab-count {label} {drawn}"))
                                    .type_style(theme.typography.sm())
                                    .text_color(colors.text_tertiary)
                                    .font_features(Typography::tabular_features())
                                    .child(count)
                            }))
                            .when(is_selected, |tab| {
                                // The underline sits over the strip's divider, or the host's
                                // line just under the strip.
                                tab.child(
                                    div()
                                        .absolute()
                                        .left_0()
                                        .right_0()
                                        .bottom(-metrics::HAIRLINE)
                                        .h(metrics::TAB_UNDERLINE)
                                        .rounded_full()
                                        .bg(colors.text_primary),
                                )
                            })
                            .when_some(handler.filter(|_| !is_selected), |tab, handler| {
                                tab.on_click(move |_, window, cx| handler(index, window, cx))
                            })
                    }),
            )
            .when(ring, |strip| {
                strip.child(focus_ring(metrics::RADIUS_MD, Pixels::ZERO, &colors))
            })
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Context, Render, TestAppContext};

    use super::*;

    struct Strip;

    impl Render for Strip {
        fn render(&mut self, _: &mut Window, _: &mut Context<'_, Self>) -> impl IntoElement {
            Tabs::new("strip")
                .tab("Open", Some(12_480))
                .tab("Closed", Some(7))
        }
    }

    /// A tab's count is written in the user's number format: plain digits, or grouped once
    /// the "Thousands separator" setting is on, in the frame after it changes.
    #[gpui::test]
    fn counts_follow_the_digit_grouping(cx: &mut TestAppContext) {
        let (_, cx) = cx.add_window_view(|_, _| Strip);
        cx.run_until_parked();
        assert!(cx.debug_bounds("tab-count Open 12480").is_some());
        assert!(cx.debug_bounds("tab-count Closed 7").is_some());

        cx.update(|window, cx| {
            cx.set_global(crate::DigitGrouping(true));
            window.refresh();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("tab-count Open 12,480").is_some());
        assert!(cx.debug_bounds("tab-count Open 12480").is_none());
        assert!(cx.debug_bounds("tab-count Closed 7").is_some());
    }
}
