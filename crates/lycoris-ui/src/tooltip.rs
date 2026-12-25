//! Tooltips.
//!
//! The first tooltip waits for the pointer to rest ([`motion::TOOLTIP_DELAY`]) and fades in. From
//! then on the pointer is reading: while a tooltip shows, and for [`motion::TOOLTIP_WARM`] after
//! it hid, the next one appears at once and without a fade, so a row of icon buttons can be read
//! by moving along it. Every tooltip hides at once.

use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, AnyView, App, AppContext as _, Context, Global,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement, Styled as _, Task, Window, div,
};
use lycoris_theme::{ActiveTheme, Elevation, metrics, motion};

use crate::StyledExt;

/// A tooltip: short text and an optional shortcut after two spaces, on a level-1 surface.
///
/// Attach it to any element with an id with [`TooltipExt::hint`], or, where no `App` is at hand,
/// with GPUI's `.tooltip(Tooltip::builder("Show graph", Some("G".into())))`, which always waits
/// the full delay. It hides when the pointer leaves. Use it only for icon-only controls, truncated text, relative times and SHAs.
#[derive(Clone, Debug)]
pub struct Tooltip {
    text: SharedString,
    shortcut: Option<SharedString>,
    /// Whether it fades in: the first of a reading (module docs).
    fades_in: bool,
}

impl Tooltip {
    /// A tooltip reading `text`, followed by `shortcut` (written like "Ctrl+Shift+P") when
    /// there is one.
    pub fn new(text: impl Into<SharedString>, shortcut: Option<SharedString>) -> Self {
        Self {
            text: text.into(),
            shortcut,
            fades_in: false,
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
        move |_, cx| {
            cx.new(|cx| {
                let first = !Reading::is_on(cx);
                Reading::start(cx);
                cx.on_release(|_, cx| Reading::end_soon(cx)).detach();
                Self {
                    fades_in: first,
                    ..self.clone()
                }
            })
            .into()
        }
    }
}

/// Attaches tooltips that keep up with a pointer already reading them (module docs).
pub trait TooltipExt: StatefulInteractiveElement {
    /// Shows `tooltip` when the pointer rests here, or at once while others are being read.
    #[must_use]
    fn hint(self, tooltip: Tooltip, cx: &App) -> Self {
        self.tooltip(tooltip.into_builder())
            .tooltip_show_delay(if Reading::is_on(cx) {
                Duration::ZERO
            } else {
                motion::TOOLTIP_DELAY
            })
    }
}

impl<E: StatefulInteractiveElement> TooltipExt for E {}

/// Whether tooltips are being read: one shows, or one hid less than [`motion::TOOLTIP_WARM`]
/// ago.
#[derive(Default)]
struct Reading {
    on: bool,
    /// Ends the reading, once no tooltip shows.
    end: Option<Task<()>>,
}

impl Global for Reading {}

impl Reading {
    fn is_on(cx: &App) -> bool {
        cx.try_global::<Self>().is_some_and(|reading| reading.on)
    }

    /// A tooltip shows.
    fn start(cx: &mut App) {
        let reading = cx.default_global::<Self>();
        reading.on = true;
        reading.end = None;
    }

    /// A tooltip hid. Unless another shows first, the reading ends after a moment; elements
    /// hold the delay they were drawn with, so the windows draw once more then.
    fn end_soon(cx: &mut App) {
        let end = cx.spawn(async move |cx| {
            cx.background_executor().timer(motion::TOOLTIP_WARM).await;
            cx.update(|cx| {
                cx.default_global::<Self>().on = false;
                cx.refresh_windows();
            });
        });
        cx.default_global::<Self>().end = Some(end);
    }
}

impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let text = self.text.clone();
        let tooltip = div()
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
            }));
        if !self.fades_in {
            return tooltip.into_any_element();
        }
        // Under reduced motion GPUI draws the end state at once.
        tooltip
            .with_animation(
                "tooltip-enter",
                Animation::new(motion::TOOLTIP_ENTER).with_easing(motion::ease_out),
                gpui::Styled::opacity,
            )
            .into_any_element()
    }
}
