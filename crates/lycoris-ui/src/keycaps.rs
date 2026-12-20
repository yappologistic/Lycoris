//! Keyboard shortcut chips.
//!
//! A shortcut is one or more keystrokes. The keys of one keystroke (a chord: "Ctrl" "K") sit
//! close together; the keystrokes of a sequence ("G" then "P") are set apart by a wider gap, so
//! a sequence never reads as a chord.

use gpui::{App, IntoElement, ParentElement, RenderOnce, SharedString, Styled, Window, div};
use lycoris_theme::{ActiveTheme, metrics};

use crate::StyledExt;

/// A row of keycaps, one per key: "Ctrl" "K"; a sequence's keystrokes in groups ("G"  "P").
#[derive(Clone, Debug, IntoElement)]
pub struct Keycaps {
    /// The keystrokes in order, each the keys held together.
    chords: Vec<Vec<SharedString>>,
    disabled: bool,
}

impl Keycaps {
    /// Keycaps for one keystroke's `keys`, in order.
    pub fn new(keys: impl IntoIterator<Item = impl Into<SharedString>>) -> Self {
        Self::sequence([keys])
    }

    /// Keycaps for a sequence of keystrokes, each given as its keys in order: `[["G"],
    /// ["P"]]` for "g p". The keystrokes are set apart by a wider gap than the keys of one.
    pub fn sequence(
        chords: impl IntoIterator<Item = impl IntoIterator<Item = impl Into<SharedString>>>,
    ) -> Self {
        Self {
            chords: chords
                .into_iter()
                .map(|keys| keys.into_iter().map(Into::into).collect())
                .collect(),
            disabled: false,
        }
    }

    /// Dims the keys to match a disabled row or button beside them, so a shortcut never
    /// looks more available than the action it triggers.
    #[must_use]
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

impl RenderOnce for Keycaps {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let style = theme.typography.xs();
        // A tinted cap, no outline: the tint reads on the desk, the sheet and menus.
        let text = if self.disabled {
            colors.text_disabled
        } else {
            colors.text_secondary
        };
        let cap = move |key: SharedString| {
            div()
                .flex()
                .items_center()
                .justify_center()
                .h(metrics::KEYCAP_SIZE)
                .min_w(metrics::KEYCAP_SIZE)
                .px_1()
                .rounded(metrics::RADIUS_SM)
                .bg(colors.chip_fill)
                .type_style(style)
                .text_color(text)
                .child(key)
        };
        div()
            .flex()
            .flex_none()
            .gap_1p5()
            .children(self.chords.into_iter().map(move |keys| {
                div()
                    .flex()
                    .flex_none()
                    .gap_0p5()
                    .children(keys.into_iter().map(cap))
            }))
    }
}

/// Keycaps followed by the verb they trigger: "Ctrl K Commands".
#[derive(Clone, Debug, IntoElement)]
pub struct KeyHint {
    keys: Keycaps,
    label: SharedString,
}

impl KeyHint {
    /// A hint for `label` triggered by `keys`.
    pub fn new(
        keys: impl IntoIterator<Item = impl Into<SharedString>>,
        label: impl Into<SharedString>,
    ) -> Self {
        Self::with_keycaps(Keycaps::new(keys), label)
    }

    /// A hint for `label` triggered by the keystrokes `keys` already shows (a sequence).
    pub fn with_keycaps(keys: Keycaps, label: impl Into<SharedString>) -> Self {
        Self {
            keys,
            label: label.into(),
        }
    }
}

impl RenderOnce for KeyHint {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .gap_1p5()
            .child(self.keys)
            .child(self.label)
    }
}
