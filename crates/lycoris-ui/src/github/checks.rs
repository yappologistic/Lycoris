//! [`CiDot`]: the combined state of a commit's checks, as a status dot beside its summary.

use gpui::{
    App, IntoElement, ParentElement as _, RenderOnce, SharedString, Styled as _, Window, div,
};
use lycoris_theme::{ActiveTheme as _, Typography};

use crate::{StateTone, StatusDot, StyledExt as _};

/// The combined state of a commit's checks and statuses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CiState {
    /// Every required check passed.
    Passing,
    /// At least one check failed or errored.
    Failing,
    /// Checks are queued or running, or an expected status has not reported yet.
    Pending,
}

impl CiState {
    /// The state's colour: success, danger or warning.
    pub fn tone(self) -> StateTone {
        match self {
            Self::Passing => StateTone::Success,
            Self::Failing => StateTone::Danger,
            Self::Pending => StateTone::Warning,
        }
    }

    /// The state's word, used when no summary is given.
    pub fn label(self) -> &'static str {
        match self {
            Self::Passing => "Passing",
            Self::Failing => "Failing",
            Self::Pending => "Pending",
        }
    }
}

/// A 6 px dot in the checks' colour beside their summary ("4/4", "1 failing"), or beside the
/// state's word when there is no summary. The dot never stands alone: the text says
/// what the colour means.
#[derive(Clone, Debug, IntoElement)]
pub struct CiDot {
    state: CiState,
    summary: Option<SharedString>,
}

impl CiDot {
    /// The dot for `state`, labelled with the state's word.
    pub fn new(state: CiState) -> Self {
        Self {
            state,
            summary: None,
        }
    }

    /// Labels the dot with `summary` instead of the state's word.
    #[must_use]
    pub fn summary(mut self, summary: impl Into<SharedString>) -> Self {
        self.summary = Some(summary.into());
        self
    }
}

impl RenderOnce for CiDot {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let text = self
            .summary
            .unwrap_or_else(|| SharedString::new_static(self.state.label()));
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1p5()
            .type_style(theme.typography.sm())
            .font_features(Typography::tabular_features())
            .text_color(theme.colors.text_tertiary)
            .whitespace_nowrap()
            .child(StatusDot::new(self.state.tone()))
            .child(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_state_has_its_own_colour_and_word() {
        let states = [CiState::Passing, CiState::Failing, CiState::Pending];
        for a in states {
            for b in states {
                if a != b {
                    assert_ne!(a.tone(), b.tone());
                    assert_ne!(a.label(), b.label());
                }
            }
        }
        assert_eq!(CiState::Failing.tone(), StateTone::Danger);
    }
}
