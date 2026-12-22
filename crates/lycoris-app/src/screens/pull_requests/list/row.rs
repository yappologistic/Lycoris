//! [`PullRequestRow`]: one pull request in a list, shared by the Pull requests
//! screen and the dashboard, laid out by the shared [`ItemRow`] so it measures like an
//! issue row.
//!
//! - line 1: the unread dot, the state icon, the title, "Draft", up to two labels;
//! - line 2, quiet: `#418` by the author's avatar and login, the update age, then the checks
//!   (dot and "4/4" or "1 failing"), the review decision and the comment count, each a column
//!   of its own rather than a dot-joined string;
//! - the right column: what it changes ("+46 −15", the [`DiffStat`] the detail header and
//!   History use) over `head → base` in the code font; then the reviewers' avatars.
//!
//! Each indicator carries a shape or a word besides its colour. The mapping from the
//! GitHub models to the chips' plain data lives here as small pure functions, tested below.

use gpui::{
    App, ClickEvent, ElementId, InteractiveElement as _, IntoElement, ParentElement as _,
    RenderOnce, SharedString, Styled as _, Window, div, prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_github::{ChecksSummary, PullRow, PullState, ReviewDecision as Decision, RollupState};
use lycoris_theme::{ActiveTheme as _, Typography, metrics};
use lycoris_ui::github::{
    CiDot, CiState, ItemState, LabelChip, LabelChips, Person, ReviewDecision, ReviewState,
};
use lycoris_ui::{Avatar, AvatarSize, DiffStat, Icon, RowSelection, StyledExt as _, Surface};

use crate::clock::Age;
use crate::inline_text::TitleText;
use crate::item_row::{ItemRow, meta_color};

type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

/// The most of a row's branch line "→ base" takes, as a share of it.
const BASE_SHARE: f32 = 0.5;

/// The state a row shows for `row`.
pub(crate) fn item_state(row: &PullRow) -> ItemState {
    match row.state {
        PullState::Open if row.draft => ItemState::PullDraft,
        PullState::Open => ItemState::PullOpen,
        PullState::Merged => ItemState::PullMerged,
        PullState::Closed => ItemState::PullClosed,
    }
}

/// The checks column: the state and what the dot says ("4/4", "1 failing", "2 running").
pub(crate) fn checks_look(checks: &ChecksSummary) -> (CiState, String) {
    let counts = checks.counts;
    let total = checks.total();
    match checks.state {
        RollupState::Failure => {
            // GitHub's rollup can fail on a status this summary cannot count (an error
            // reported without a context count); the dot still says failing.
            let failed = counts.failure.max(1);
            (CiState::Failing, format!("{failed} failing"))
        }
        RollupState::Pending if counts.pending > 0 => {
            (CiState::Pending, format!("{} running", counts.pending))
        }
        RollupState::Pending => (CiState::Pending, "Pending".to_owned()),
        RollupState::Success if total > 0 => {
            let passed = counts.success + counts.neutral;
            (CiState::Passing, format!("{passed}/{total}"))
        }
        RollupState::Success => (CiState::Passing, "Passing".to_owned()),
    }
}

/// The review column, or `None` when the base branch requires no review (or GitHub sent a
/// decision this client does not know).
pub(crate) fn review_state(decision: Option<Decision>) -> Option<ReviewState> {
    match decision? {
        Decision::Approved => Some(ReviewState::Approved),
        Decision::ChangesRequested => Some(ReviewState::ChangesRequested),
        Decision::ReviewRequired => Some(ReviewState::ReviewRequired),
        _ => None,
    }
}

/// One pull request row. Build it with [`PullRequestRow::new`], then set its selection,
/// unread marker and whether it names the repository (the dashboard spans repositories).
#[derive(IntoElement)]
pub struct PullRequestRow {
    id: ElementId,
    row: PullRow,
    selection: RowSelection,
    unread: bool,
    show_repo: bool,
    /// The row is narrow: labels collapse to their count so the title keeps the room.
    compact: bool,
    surface: Surface,
    on_click: Option<ClickHandler>,
}

impl PullRequestRow {
    /// The row for `row`, unselected and read.
    pub fn new(id: impl Into<ElementId>, row: &PullRow) -> Self {
        Self {
            id: id.into(),
            row: row.clone(),
            selection: RowSelection::None,
            unread: false,
            show_repo: false,
            compact: false,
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

    /// Marks the pull request as changed since it was last opened in Lycoris.
    #[must_use]
    pub fn unread(mut self, unread: bool) -> Self {
        self.unread = unread;
        self
    }

    /// Names the repository before the number (`octo-org/hello #418`), for lists that span
    /// repositories.
    #[must_use]
    pub fn show_repo(mut self, show: bool) -> Self {
        self.show_repo = show;
        self
    }

    /// Makes room for the title in a narrow list: the labels collapse to
    /// their count ("2 labels").
    #[must_use]
    pub fn compact(mut self, compact: bool) -> Self {
        self.compact = compact;
        self
    }

    /// Sets the surface the row sits on, which decides its fills.
    #[must_use]
    pub fn surface(mut self, surface: Surface) -> Self {
        self.surface = surface;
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

impl std::fmt::Debug for PullRequestRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PullRequestRow")
            .field("number", &self.row.number)
            .field("selection", &self.selection)
            .field("unread", &self.unread)
            .finish_non_exhaustive()
    }
}

impl RenderOnce for PullRequestRow {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors;
        let typography = theme.typography.clone();
        let meta = meta_color(self.selection, self.surface, &colors);
        let row = self.row;
        let updated = row.updated_at.timestamp();
        let pull_number = row.number;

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
                        row.title.clone(),
                        typography.md_medium(),
                        colors.text_primary,
                    )),
            )
            .when(row.draft && row.state == PullState::Open, |line| {
                line.child(
                    div()
                        .flex_none()
                        .flex()
                        .items_center()
                        .h(metrics::LABEL_HEIGHT)
                        .px_1p5()
                        .rounded(metrics::RADIUS_SM)
                        .bg(colors.chip_fill)
                        .type_style(typography.sm())
                        .text_color(meta)
                        .child("Draft"),
                )
            })
            .when(!row.labels.is_empty(), |line| {
                let total = usize::try_from(row.label_count).unwrap_or(usize::MAX);
                let chips = row
                    .labels
                    .iter()
                    .map(|label| LabelChip::new(label.name.clone(), &label.color));
                let shown = if self.compact { 0 } else { 2 };
                line.child(
                    div()
                        .debug_selector(move || format!("pull-labels-{pull_number}"))
                        .flex_none()
                        .child(LabelChips::new(chips).max(shown).total(total)),
                )
            });

        let number = if self.show_repo {
            format!("{} #{}", row.repo, row.number)
        } else {
            format!("#{}", row.number)
        };
        let author = row.author.as_ref().map(|author| {
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .child("by")
                .child(
                    Avatar::new(author.login.clone())
                        .size(AvatarSize::Xs)
                        .when(!author.avatar_url.is_empty(), |avatar| {
                            avatar.image(SharedString::from(author.avatar_url.clone()))
                        }),
                )
                .child(author.login.clone())
        });
        let checks = row.checks.as_ref().map(|checks| {
            let (state, summary) = checks_look(checks);
            CiDot::new(state).summary(summary)
        });
        let review = review_state(row.review_decision).map(ReviewDecision::new);
        let comments = (row.comments > 0).then(|| {
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .child(
                    Icon::new(IconName::MessageSquare)
                        .size(metrics::ICON_XS)
                        .color(meta),
                )
                .child(row.comments.to_string())
        });
        // Quiet, like the rest of the line: the base branch beside it says what it is on.
        let stack = row.stack.map(|stack| {
            div()
                .debug_selector(move || format!("pull-stack-{pull_number}"))
                .flex_none()
                .child(format!("Stack {}/{}", stack.position, stack.size))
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
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_1p5()
                    .child(number)
                    .children(author),
            )
            .child(
                div()
                    .debug_selector(move || format!("pull-updated-{pull_number}"))
                    .flex_none()
                    .child(Age::short("pull-updated", updated).prefix("updated ")),
            )
            .children(checks)
            .children(review)
            .children(comments)
            .children(stack);

        let number = row.number;
        let diffstat = row.diffstat.map(|stat| {
            div()
                .debug_selector(move || format!("pull-diffstat-{number}"))
                .child(DiffStat::new(stat.additions, stat.deletions))
        });
        // A long head branch gives way before "→ base", which says where it merges; a long
        // base (a stacked pull request's) takes at most half the line, so both stay readable.
        let branches = div()
            .flex()
            .min_w_0()
            .max_w_full()
            .whitespace_nowrap()
            .font_family(typography.code_family.clone())
            .type_style(typography.code_sm())
            .text_color(meta)
            .child(
                div()
                    .debug_selector(move || format!("pull-head-{number}"))
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .child(row.head.clone()),
            )
            .child(
                div()
                    .debug_selector(move || format!("pull-base-{number}"))
                    .flex_none()
                    .max_w(gpui::relative(BASE_SHARE))
                    .overflow_hidden()
                    .text_ellipsis()
                    .child(format!(" → {}", row.base)),
            );
        let people: Vec<Person> = row
            .reviewers
            .iter()
            .map(|reviewer| {
                Person::new(
                    reviewer.login.clone(),
                    reviewer.avatar_url.clone().map(SharedString::from),
                )
            })
            .collect();

        ItemRow::new(self.id, item_state(&row), title_line, meta_line)
            .unread(self.unread, Some(format!("pull-unread-{number}")))
            .side(div().children(diffstat), branches)
            .people("Reviewers", people)
            .selection(self.selection)
            .surface(self.surface)
            .on_click(self.on_click)
    }
}

#[cfg(test)]
mod tests {
    use lycoris_github::CheckCounts;

    use super::*;

    fn checks(state: RollupState, pending: usize, success: usize, failure: usize) -> ChecksSummary {
        ChecksSummary {
            state,
            counts: CheckCounts {
                pending,
                success,
                failure,
                neutral: 1,
            },
        }
    }

    #[test]
    fn checks_read_as_counts_people_scan_for() {
        assert_eq!(
            checks_look(&checks(RollupState::Success, 0, 3, 0)),
            (CiState::Passing, "4/4".to_owned()),
            "neutral checks count as passed"
        );
        assert_eq!(
            checks_look(&checks(RollupState::Failure, 1, 2, 2)),
            (CiState::Failing, "2 failing".to_owned()),
            "a failure wins over running checks"
        );
        assert_eq!(
            checks_look(&checks(RollupState::Pending, 2, 1, 0)),
            (CiState::Pending, "2 running".to_owned())
        );
        let empty = ChecksSummary {
            state: RollupState::Failure,
            counts: CheckCounts::default(),
        };
        assert_eq!(
            checks_look(&empty),
            (CiState::Failing, "1 failing".to_owned())
        );
    }

    #[test]
    fn decisions_map_to_their_review_column() {
        assert_eq!(review_state(None), None);
        assert_eq!(
            review_state(Some(Decision::ChangesRequested)),
            Some(ReviewState::ChangesRequested)
        );
        assert_eq!(review_state(Some(Decision::Unknown)), None);
    }
}
