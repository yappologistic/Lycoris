//! [`IssueRow`]: one issue in the list, laid out by the shared [`ItemRow`], so it
//! measures and aligns like a pull request row.
//!
//! - line 1: the state icon (open, completed, not planned, duplicate), the title, the issue
//!   type as a muted chip ([`TypeChip`]), up to two labels as muted chips with a colour dot;
//! - line 2, quiet, under the title: `#231 opened by` the author's avatar and login (as a
//!   pull request row shows its author, through the same avatar cache), the update age, the
//!   comment count, the sub-issue progress ("2/5") and the milestone with its icon, each a
//!   column of its own;
//! - the people slot: the assignees' avatars.
//!
//! Each indicator carries a shape or a word besides its colour.

use gpui::{
    App, ClickEvent, ElementId, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    RenderOnce, SharedString, Styled as _, Window, div, prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_github::{CloseReason, IssueState, IssueSummary, IssueType, IssueTypeColor};
use lycoris_theme::{ActiveTheme as _, Colors, Typography, metrics};
use lycoris_ui::github::{ItemState, LabelChip, LabelChips, Person};
use lycoris_ui::{Avatar, AvatarSize, Icon, RowSelection, StyledExt as _, Surface};

use crate::clock::Age;
use crate::inline_text::TitleText;
use crate::item_row::{ItemRow, meta_color};

type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

/// The chip state an issue shows. A closed issue without a reason (closed before GitHub
/// had reasons) or reopened-then-closed reads as completed, as on GitHub.
pub(crate) fn item_state(state: IssueState) -> ItemState {
    match state {
        IssueState::Open => ItemState::IssueOpen,
        IssueState::Closed(Some(CloseReason::NotPlanned)) => ItemState::IssueNotPlanned,
        IssueState::Closed(Some(CloseReason::Duplicate)) => ItemState::IssueDuplicate,
        IssueState::Closed(_) => ItemState::IssueCompleted,
    }
}

/// The theme colour of an issue type's dot: GitHub's eight type colours mapped onto the
/// theme's semantic and lane colours, so both themes keep their contrast. An unknown colour
/// is neutral.
pub(crate) fn type_color(color: IssueTypeColor, colors: &Colors) -> Hsla {
    match color {
        IssueTypeColor::Blue => colors.graph_lane_1,
        IssueTypeColor::Pink => colors.graph_lane_2,
        IssueTypeColor::Green => colors.success,
        IssueTypeColor::Yellow => colors.graph_lane_4,
        IssueTypeColor::Orange => colors.warning,
        IssueTypeColor::Purple => colors.state_merged,
        IssueTypeColor::Red => colors.danger,
        IssueTypeColor::Gray | IssueTypeColor::Other => colors.state_neutral,
    }
}

/// An issue's type (`Bug`, `Feature`) as a muted chip: the name on the chip fill with a dot
/// in the type's colour, the shape of a label chip, so the two read as one family. The
/// colour never fills the chip.
#[derive(Clone, Debug, IntoElement)]
pub(crate) struct TypeChip {
    kind: IssueType,
}

impl TypeChip {
    /// The chip of `kind`.
    pub(crate) fn new(kind: &IssueType) -> Self {
        Self { kind: kind.clone() }
    }
}

impl RenderOnce for TypeChip {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        div()
            .debug_selector(|| "issue-type-chip".into())
            .flex()
            .flex_none()
            .items_center()
            .gap_1p5()
            .h(metrics::LABEL_HEIGHT)
            .px_1p5()
            .rounded(metrics::RADIUS_SM)
            .bg(colors.chip_fill)
            .type_style(theme.typography.sm())
            .text_color(colors.text_secondary)
            .whitespace_nowrap()
            .child(
                div()
                    .flex_none()
                    .size(metrics::LABEL_DOT)
                    .rounded_full()
                    .bg(type_color(self.kind.color, &colors)),
            )
            .child(self.kind.name)
    }
}

/// The people avatars show for `actors`.
pub(crate) fn people<'a>(
    actors: impl IntoIterator<Item = &'a lycoris_github::Actor>,
) -> Vec<Person> {
    actors
        .into_iter()
        .map(|actor| {
            let url = (!actor.avatar_url.is_empty())
                .then(|| SharedString::from(actor.avatar_url.clone()));
            Person::new(actor.login.clone(), url)
        })
        .collect()
}

/// One issue row. Build it with [`IssueRow::new`], then set its selection.
#[derive(IntoElement)]
pub struct IssueRow {
    id: ElementId,
    issue: IssueSummary,
    selection: RowSelection,
    surface: Surface,
    on_click: Option<ClickHandler>,
}

impl IssueRow {
    /// The row for `issue`, unselected.
    pub fn new(id: impl Into<ElementId>, issue: &IssueSummary) -> Self {
        Self {
            id: id.into(),
            issue: issue.clone(),
            selection: RowSelection::None,
            surface: Surface::Panel,
            on_click: None,
        }
    }

    /// Sets the selection state.
    #[must_use]
    pub fn selection(mut self, selection: RowSelection) -> Self {
        self.selection = selection;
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

impl std::fmt::Debug for IssueRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IssueRow")
            .field("number", &self.issue.number)
            .field("selection", &self.selection)
            .finish_non_exhaustive()
    }
}

impl RenderOnce for IssueRow {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let meta = meta_color(self.selection, self.surface, &colors);
        let issue = self.issue;
        let updated = issue.updated_at.timestamp();

        let title_line = div()
            .flex()
            .items_center()
            .gap_2()
            .min_w_0()
            .child(
                div()
                    .flex_shrink(1.)
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .type_style(typography.md_medium())
                    .child(TitleText::new(
                        issue.title.clone(),
                        typography.md_medium(),
                        colors.text_primary,
                    )),
            )
            .when_some(issue.issue_type.as_ref(), |line, kind| {
                line.child(TypeChip::new(kind))
            })
            .when(!issue.labels.is_empty(), |line| {
                let chips = issue
                    .labels
                    .iter()
                    .map(|label| LabelChip::new(label.name.clone(), &label.color));
                line.child(LabelChips::new(chips).max(2).total(issue.labels.len()))
            });

        let author = match &issue.author {
            Some(author) => div()
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .child("opened by")
                .child(
                    Avatar::new(author.login.clone())
                        .size(AvatarSize::Xs)
                        .when(!author.avatar_url.is_empty(), |avatar| {
                            avatar.image(SharedString::from(author.avatar_url.clone()))
                        }),
                )
                .child(author.login.clone()),
            None => div().flex_none().child("opened by a deleted user"),
        };
        let opened = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1p5()
            .child(format!("#{}", issue.number))
            .child(author);
        let with_icon = |icon: IconName, text: String| {
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .child(Icon::new(icon).size(metrics::ICON_XS).color(meta))
                .child(text)
        };
        let comments = (issue.comments > 0)
            .then(|| with_icon(IconName::MessageSquare, issue.comments.to_string()));
        let progress = issue.sub_issues.map(|progress| {
            with_icon(
                IconName::CircleDashed,
                format!("{}/{}", progress.completed, progress.total),
            )
        });
        let milestone = issue.milestone.clone().map(|milestone| {
            div()
                .flex()
                .flex_shrink(1.)
                .min_w_0()
                .items_center()
                .gap_1()
                .child(
                    Icon::new(IconName::Milestone)
                        .size(metrics::ICON_XS)
                        .color(meta),
                )
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(milestone),
                )
        });
        let meta_line = div()
            .flex()
            .items_center()
            .gap_4()
            .min_w_0()
            .type_style(typography.sm())
            .font_features(Typography::tabular_features())
            .text_color(meta)
            .whitespace_nowrap()
            .child(opened)
            .child(
                div()
                    .flex_none()
                    .child(Age::short("issue-updated", updated).prefix("updated ")),
            )
            .children(comments)
            .children(progress)
            .children(milestone);

        ItemRow::new(self.id, item_state(issue.state), title_line, meta_line)
            .people("Assignees", people(&issue.assignees))
            .selection(self.selection)
            .surface(self.surface)
            .on_click(self.on_click)
    }
}

#[cfg(test)]
mod tests {
    use lycoris_github::{CloseReason, IssueState, IssueTypeColor};
    use lycoris_theme::Colors;
    use lycoris_ui::github::ItemState;

    use super::{item_state, type_color};

    #[test]
    fn type_colours_differ_and_unknown_ones_are_neutral() {
        for colors in [Colors::dark(), Colors::light()] {
            let all = [
                IssueTypeColor::Blue,
                IssueTypeColor::Pink,
                IssueTypeColor::Green,
                IssueTypeColor::Yellow,
                IssueTypeColor::Orange,
                IssueTypeColor::Purple,
                IssueTypeColor::Red,
                IssueTypeColor::Gray,
            ];
            let shown: Vec<_> = all
                .iter()
                .map(|color| type_color(*color, &colors))
                .collect();
            for (index, color) in shown.iter().enumerate() {
                assert!(
                    !shown[..index].contains(color),
                    "{:?} looks like an earlier type colour",
                    all[index]
                );
            }
            assert_eq!(
                type_color(IssueTypeColor::Other, &colors),
                colors.state_neutral
            );
        }
    }

    #[test]
    fn close_reasons_pick_the_state_icon() {
        assert_eq!(item_state(IssueState::Open), ItemState::IssueOpen);
        assert_eq!(
            item_state(IssueState::Closed(Some(CloseReason::NotPlanned))),
            ItemState::IssueNotPlanned
        );
        assert_eq!(
            item_state(IssueState::Closed(Some(CloseReason::Duplicate))),
            ItemState::IssueDuplicate
        );
        for reason in [
            None,
            Some(CloseReason::Completed),
            Some(CloseReason::Reopened),
        ] {
            assert_eq!(
                item_state(IssueState::Closed(reason)),
                ItemState::IssueCompleted
            );
        }
    }
}
