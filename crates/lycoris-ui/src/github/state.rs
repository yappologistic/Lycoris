//! The state of a pull request or issue: its icon, colour and word, drawn as the header's
//! [`StatePill`] or a row's [`StateIcon`].

use gpui::{App, IntoElement, Pixels, RenderOnce, Window};
use lycoris_assets::IconName;
use lycoris_theme::{ActiveTheme as _, metrics};

use crate::{Icon, StateChip, StateTone};

/// What a pull request or issue is, as GitHub reports it. Pull requests and issues share the
/// enum because the inbox and search lists mix them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ItemState {
    /// An open pull request ready for review.
    PullOpen,
    /// An open pull request marked as a draft.
    PullDraft,
    /// A merged pull request.
    PullMerged,
    /// A pull request closed without merging.
    PullClosed,
    /// An open issue.
    IssueOpen,
    /// An issue closed as completed.
    IssueCompleted,
    /// An issue closed as not planned.
    IssueNotPlanned,
    /// An issue closed as a duplicate of another.
    IssueDuplicate,
}

impl ItemState {
    /// Every state, for tests and galleries.
    pub const ALL: [ItemState; 8] = [
        Self::PullOpen,
        Self::PullDraft,
        Self::PullMerged,
        Self::PullClosed,
        Self::IssueOpen,
        Self::IssueCompleted,
        Self::IssueNotPlanned,
        Self::IssueDuplicate,
    ];

    /// The state's icon (Lucide names): the pull request glyphs for pull requests, the
    /// circles for issues.
    pub fn icon(self) -> IconName {
        match self {
            Self::PullOpen => IconName::GitPullRequest,
            Self::PullDraft => IconName::GitPullRequestDraft,
            Self::PullMerged => IconName::GitMerge,
            Self::PullClosed => IconName::GitPullRequestClosed,
            Self::IssueOpen => IconName::CircleDot,
            Self::IssueCompleted => IconName::CircleCheck,
            Self::IssueNotPlanned | Self::IssueDuplicate => IconName::CircleSlash,
        }
    }

    /// The state's colour: open is success, merged and completed share the one purple,
    /// closed pull requests are danger, drafts and issues closed without completing are
    /// neutral.
    pub fn tone(self) -> StateTone {
        match self {
            Self::PullOpen | Self::IssueOpen => StateTone::Success,
            Self::PullMerged | Self::IssueCompleted => StateTone::Merged,
            Self::PullClosed => StateTone::Danger,
            Self::PullDraft | Self::IssueNotPlanned | Self::IssueDuplicate => StateTone::Neutral,
        }
    }

    /// The state's word, sentence case ("Open", "Not planned"). An issue closed as completed
    /// reads "Closed", as GitHub says it; its purple and check icon say how it closed.
    pub fn label(self) -> &'static str {
        match self {
            Self::PullOpen | Self::IssueOpen => "Open",
            Self::PullDraft => "Draft",
            Self::PullMerged => "Merged",
            Self::PullClosed | Self::IssueCompleted => "Closed",
            Self::IssueNotPlanned => "Not planned",
            Self::IssueDuplicate => "Duplicate",
        }
    }
}

/// The one state chip of a pull request's or issue's header: icon and word in the state's
/// colour on its subtle background ("Open", "Merged", "Draft").
#[derive(Clone, Copy, Debug, IntoElement)]
pub struct StatePill {
    state: ItemState,
}

impl StatePill {
    /// The pill for `state`.
    pub fn new(state: ItemState) -> Self {
        Self { state }
    }
}

impl RenderOnce for StatePill {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        StateChip::new(self.state.icon(), self.state.label(), self.state.tone())
    }
}

/// A state's icon alone, in its colour: the leading glyph of a list row. The shape carries the
/// state, so the row needs no word for it.
#[derive(Clone, Copy, Debug, IntoElement)]
pub struct StateIcon {
    state: ItemState,
    size: Pixels,
}

impl StateIcon {
    /// A 16 px icon for `state`.
    pub fn new(state: ItemState) -> Self {
        Self {
            state,
            size: metrics::ICON_MD,
        }
    }

    /// Sets the size; use one of the `metrics::ICON_*` sizes.
    #[must_use]
    pub fn size(mut self, size: Pixels) -> Self {
        self.size = size;
        self
    }
}

impl RenderOnce for StateIcon {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        Icon::new(self.state.icon())
            .size(self.size)
            .color(self.state.tone().color(&cx.theme().colors))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn states_that_share_a_colour_differ_in_shape_or_word() {
        // Colour is never the only signal: two states may share a tone only when their
        // icon or word tells them apart.
        for a in ItemState::ALL {
            for b in ItemState::ALL {
                if a != b && a.tone() == b.tone() {
                    assert!(
                        a.icon() != b.icon() || a.label() != b.label(),
                        "{a:?} and {b:?} look the same"
                    );
                }
            }
        }
    }

    #[test]
    fn pull_request_states_each_have_their_own_icon() {
        let pulls = [
            ItemState::PullOpen,
            ItemState::PullDraft,
            ItemState::PullMerged,
            ItemState::PullClosed,
        ];
        let icons: HashSet<IconName> = pulls.iter().map(|state| state.icon()).collect();
        assert_eq!(icons.len(), pulls.len());
    }

    #[test]
    fn a_completed_issue_reads_closed_in_purple_with_its_check() {
        let completed = ItemState::IssueCompleted;
        assert_eq!(completed.label(), "Closed");
        assert_eq!(completed.tone(), StateTone::Merged);
        assert_eq!(completed.icon(), IconName::CircleCheck);
        assert_eq!(ItemState::IssueNotPlanned.label(), "Not planned");
    }

    #[test]
    fn merged_and_completed_are_the_only_purple_states() {
        let merged: Vec<ItemState> = ItemState::ALL
            .into_iter()
            .filter(|state| state.tone() == StateTone::Merged)
            .collect();
        assert_eq!(merged, [ItemState::PullMerged, ItemState::IssueCompleted]);
        assert_eq!(ItemState::PullDraft.tone(), StateTone::Neutral);
        assert_eq!(ItemState::PullClosed.tone(), StateTone::Danger);
    }
}
