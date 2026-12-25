//! Tooltips.
//!
//! The first tooltip waits for the pointer to rest ([`motion::TOOLTIP_DELAY`]) and fades in. From
//! then on the pointer is reading: while a tooltip shows, and for [`motion::TOOLTIP_WARM`] after
//! it hid, the next one appears at once and without a fade, so a row of icon buttons can be read
//! by moving along it. Every tooltip hides at once, and a click ends the reading: the tooltip of
//! the button just pressed does not come straight back over what it opened.

use std::{cell::Cell, mem, rc::Rc, time::Duration};

use gpui::{
    Animation, AnimationExt as _, AnyView, App, AppContext as _, Context, Global,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement, Styled as _, Task, Window, canvas, div,
};
use lycoris_theme::{ActiveTheme, Elevation, metrics, motion};

use crate::StyledExt;

/// A tooltip: short text and an optional shortcut after two spaces, on a level-1 surface.
///
/// Attach it to any element with an id with [`TooltipExt::hint`], or, where no `App` is at hand,
/// with GPUI's `.tooltip(Tooltip::builder("Show graph", Some("G".into())))`, which always waits
/// the full delay. It hides when the pointer leaves. Use it only for icon-only controls,
/// truncated text, relative times and SHAs.
#[derive(Clone, Debug)]
pub struct Tooltip {
    text: SharedString,
    shortcut: Option<SharedString>,
    /// Whether it fades in: the first of a reading (module docs).
    fades_in: bool,
    /// Whether it counts as one that shows ([`Reading::showing`]).
    counted: bool,
}

impl Tooltip {
    /// A tooltip reading `text`, followed by `shortcut` (written like "Ctrl+Shift+P") when
    /// there is one.
    pub fn new(text: impl Into<SharedString>, shortcut: Option<SharedString>) -> Self {
        Self {
            text: text.into(),
            shortcut,
            fades_in: false,
            counted: false,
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
                Reading::shows(cx);
                cx.on_release(Self::hid).detach();
                Self {
                    fades_in: first,
                    counted: true,
                    ..self.clone()
                }
            })
            .into()
        }
    }

    /// It shows no longer.
    fn hid(&mut self, cx: &mut App) {
        if mem::take(&mut self.counted) {
            Reading::hid(cx);
        }
    }
}

/// Attaches tooltips that keep up with a pointer already reading them (module docs).
pub trait TooltipExt: StatefulInteractiveElement {
    /// Shows `tooltip` when the pointer rests here, or at once while others are being read.
    #[must_use]
    fn hint(self, tooltip: Tooltip, cx: &App) -> Self {
        self.tooltip(tooltip.into_builder())
            .on_any_mouse_down(|_, _, cx| Reading::end(cx))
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
    /// How many tooltips show. The next one is there before the last one is gone.
    showing: usize,
    /// Ends the reading, once no tooltip shows.
    ending: Option<Task<()>>,
}

impl Global for Reading {}

impl Reading {
    fn is_on(cx: &App) -> bool {
        cx.try_global::<Self>().is_some_and(|reading| reading.on)
    }

    /// A tooltip shows.
    fn shows(cx: &mut App) {
        let reading = cx.default_global::<Self>();
        reading.on = true;
        reading.showing += 1;
        reading.ending = None;
    }

    /// A tooltip hid. Unless another shows, or does soon, the reading ends after a moment.
    fn hid(cx: &mut App) {
        let reading = cx.default_global::<Self>();
        reading.showing = reading.showing.saturating_sub(1);
        if !reading.on || reading.showing > 0 {
            return;
        }
        let ending = cx.spawn(async move |cx| {
            cx.background_executor().timer(motion::TOOLTIP_WARM).await;
            cx.update(Self::end);
        });
        cx.default_global::<Self>().ending = Some(ending);
    }

    /// The reading is over. Elements hold the delay they were drawn with, so the windows draw
    /// once more.
    fn end(cx: &mut App) {
        if Self::is_on(cx) {
            cx.default_global::<Self>().on = false;
            cx.refresh_windows();
        }
    }
}

impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        // In the frame that finds the pointer gone, GPUI lays the tooltip out without painting it,
        // and drops it only in the frame after, which may be long in coming.
        let painted = Rc::new(Cell::new(false));
        let (this, shows) = (cx.weak_entity(), painted.clone());
        cx.defer(move |cx| {
            if !shows.get() {
                let _ = this.update(cx, |this, cx| this.hid(cx));
            }
        });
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
            .child(canvas(|_, _, _| {}, move |_, (), _, _| painted.set(true)).absolute())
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
