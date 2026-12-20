//! [`ReviewDecision`]: where a pull request stands with its reviewers.

use gpui::{App, IntoElement, ParentElement as _, RenderOnce, Styled as _, Window, div};
use lycoris_assets::IconName;
use lycoris_theme::{ActiveTheme as _, Colors, metrics};

use crate::{Icon, StyledExt as _};

/// A pull request's review decision under branch protection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReviewState {
    /// The required reviewers approved.
    Approved,
    /// A reviewer asked for changes.
    ChangesRequested,
    /// An approving review is still required.
    ReviewRequired,
}

impl ReviewState {
    /// The state's icon: a check, a cross, or a dashed circle for the review still to come.
    pub fn icon(self) -> IconName {
        match self {
            Self::Approved => IconName::CircleCheck,
            Self::ChangesRequested => IconName::CircleX,
            Self::ReviewRequired => IconName::CircleDashed,
        }
    }

    /// The state's words.
    pub fn label(self) -> &'static str {
        match self {
            Self::Approved => "Approved",
            Self::ChangesRequested => "Changes requested",
            Self::ReviewRequired => "Review required",
        }
    }

    /// The colour of the icon and words: success, danger, or the quiet tertiary text for a
    /// review that has not happened yet.
    pub fn color(self, colors: &Colors) -> gpui::Hsla {
        match self {
            Self::Approved => colors.success,
            Self::ChangesRequested => colors.danger,
            Self::ReviewRequired => colors.text_tertiary,
        }
    }
}

/// A review decision as a 12 px icon and its words in the decision's colour ("Approved",
/// "Changes requested", "Review required").
#[derive(Clone, Copy, Debug, IntoElement)]
pub struct ReviewDecision {
    state: ReviewState,
}

impl ReviewDecision {
    /// The decision `state`.
    pub fn new(state: ReviewState) -> Self {
        Self { state }
    }
}

impl RenderOnce for ReviewDecision {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let color = self.state.color(&theme.colors);
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .type_style(theme.typography.sm())
            .text_color(color)
            .whitespace_nowrap()
            .child(
                Icon::new(self.state.icon())
                    .size(metrics::ICON_XS)
                    .color(color),
            )
            .child(self.state.label())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_decision_has_its_own_shape() {
        let states = [
            ReviewState::Approved,
            ReviewState::ChangesRequested,
            ReviewState::ReviewRequired,
        ];
        for a in states {
            for b in states {
                if a != b {
                    assert_ne!(a.icon(), b.icon(), "{a:?} and {b:?}");
                }
            }
        }
    }
}
