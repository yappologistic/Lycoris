//! The pull request's merge status as the detail draws it: the one-line
//! merge-status strip above the Commits, Checks and Files tabs, the merge box at the end of
//! the conversation (`merge_box.rs`) inside the conversation's footer (`footer.rs`), and the
//! icon and colour of each [`MergeStatus`] line. All of it draws from the cached detail, in
//! the detail's first frame.

mod footer;
mod merge_box;

pub(crate) use footer::PullFooter;
pub(crate) use merge_box::{MergeBox, RevealMergeBox};

use gpui::{
    AnyElement, App, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div,
};
use lycoris_assets::IconName;
use lycoris_state::{MergeLine, MergeStatus, MergeTone};
use lycoris_theme::{ActiveTheme as _, Colors, metrics};
use lycoris_ui::{Icon, StyledExt as _};

use crate::conversation;

/// The icon of a line of `tone`.
pub(super) fn tone_icon(tone: MergeTone) -> IconName {
    match tone {
        MergeTone::Success => IconName::CircleCheck,
        MergeTone::Warning => IconName::TriangleAlert,
        MergeTone::Danger => IconName::CircleX,
        MergeTone::Merged => IconName::GitMerge,
        MergeTone::Neutral => IconName::GitPullRequestDraft,
        MergeTone::Pending => IconName::CircleDot,
    }
}

/// The colour of a line of `tone`.
pub(super) fn tone_color(tone: MergeTone, colors: &Colors) -> Hsla {
    match tone {
        MergeTone::Success => colors.success,
        // Waiting reads as amber, like a check still running.
        MergeTone::Warning | MergeTone::Pending => colors.warning,
        MergeTone::Danger => colors.danger,
        MergeTone::Merged => colors.state_merged,
        MergeTone::Neutral => colors.state_neutral,
    }
}

/// The merge-status strip: the headline, its detail after it, and a hairline below, in the
/// page column. Clicking it runs `on_click` (the detail shows the merge box).
pub(super) fn strip(
    status: &MergeStatus,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let colors = cx.theme().colors;
    let typography = cx.theme().typography.clone();
    let MergeLine {
        tone,
        title,
        detail,
    } = status.headline.clone();
    div()
        .flex_none()
        .border_b(metrics::HAIRLINE)
        .border_color(colors.border_subtle)
        .child(
            conversation::page_column().child(
                div()
                    .id("pull-merge-strip")
                    .debug_selector(|| "pull-merge-strip".into())
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .py_2()
                    .type_style(typography.sm())
                    .cursor_pointer()
                    .on_click(move |_, window, cx| on_click(window, cx))
                    .child(
                        Icon::new(tone_icon(tone))
                            .size(metrics::ICON_SM)
                            .color(tone_color(tone, &colors)),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_color(colors.text_primary)
                            .child(title),
                    )
                    .children(detail.map(|detail| {
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(colors.text_tertiary)
                            .child(detail)
                    })),
            ),
        )
        .into_any_element()
}
