//! The Files tab's commit picker: a button naming the commits shown ("All commits",
//! "abc1234 Fix the retry", "3 commits", "Since your last review") that opens a list of the
//! pull request's commits. A click shows one commit; Shift+click extends from the commit
//! shown to the one clicked, so a range is two clicks. "All commits" and, when the viewer's
//! last reviewed commit is known, "Since your last review" head the list.
//!
//! Picking diffs commits locally, so it needs the pull request's repository open in Lycoris;
//! without it the list says so and stays disabled.

use gpui::{
    AnyElement, App, InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, WeakEntity, Window, div,
    prelude::FluentBuilder as _,
};
use lycoris_assets::IconName;
use lycoris_github::PushedCommit;
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{
    Button, ButtonSize, HoverFill as _, PopoverAnchor, PopoverSurface, StyledExt as _,
};

use super::{CommitRange, PullFilesView};
use crate::conversation::rows::short_oid;

/// The button's label for `range` over `commits`.
pub(super) fn label(range: &CommitRange, commits: Option<&[PushedCommit]>) -> String {
    let headline = |oid: &str| {
        commits
            .and_then(|commits| commits.iter().find(|commit| commit.oid == oid))
            .map_or_else(
                || short_oid(oid),
                |commit| format!("{} {}", short_oid(oid), commit.headline),
            )
    };
    match range {
        CommitRange::All => "All commits".to_owned(),
        CommitRange::One(oid) => headline(oid),
        CommitRange::Range { first, last } => {
            let count = commits.and_then(|commits| {
                let start = commits.iter().position(|commit| &commit.oid == first)?;
                let end = commits.iter().position(|commit| &commit.oid == last)?;
                Some(end.abs_diff(start) + 1)
            });
            match count {
                Some(count) => format!("{count} commits"),
                None => format!("{}…{}", short_oid(first), short_oid(last)),
            }
        }
        CommitRange::Since(_) => "Since your last review".to_owned(),
    }
}

/// What a click on commit `oid` (at `index` of `commits`) picks: that commit alone, or with
/// Shift the range from the commit shown now to it, oldest first.
pub(super) fn pick(
    current: &CommitRange,
    commits: &[PushedCommit],
    index: usize,
    shift: bool,
) -> Option<CommitRange> {
    let oid = commits.get(index)?.oid.clone();
    let anchor = match current {
        CommitRange::One(anchor) => Some(anchor.clone()),
        CommitRange::Range { first, .. } => Some(first.clone()),
        CommitRange::All | CommitRange::Since(_) => None,
    };
    let anchor_index = anchor
        .filter(|_| shift)
        .and_then(|anchor| commits.iter().position(|commit| commit.oid == anchor));
    Some(match anchor_index {
        Some(start) if start != index => {
            let (low, high) = (start.min(index), start.max(index));
            CommitRange::Range {
                first: commits.get(low)?.oid.clone(),
                last: commits.get(high)?.oid.clone(),
            }
        }
        _ => CommitRange::One(oid),
    })
}

/// Whether commit `index` of `commits` is part of `range`.
pub(super) fn included(range: &CommitRange, commits: &[PushedCommit], index: usize) -> bool {
    let position = |oid: &str| commits.iter().position(|commit| commit.oid == oid);
    match range {
        CommitRange::All => true,
        CommitRange::One(oid) => position(oid) == Some(index),
        CommitRange::Range { first, last } => match (position(first), position(last)) {
            (Some(first), Some(last)) => (first..=last).contains(&index),
            _ => false,
        },
        CommitRange::Since(oid) => position(oid).is_some_and(|since| index > since),
    }
}

/// The picker: its button and, while open, the list.
pub(super) fn trigger(
    range: &CommitRange,
    commits: Option<&[PushedCommit]>,
    last_review: Option<&str>,
    open: bool,
    unavailable: bool,
    entity: WeakEntity<PullFilesView>,
    cx: &App,
) -> AnyElement {
    let list = open.then(|| list(range, commits, last_review, unavailable, &entity, cx));
    let button = Button::new("pull-files-commits", label(range, commits))
        .ghost()
        .size(ButtonSize::Sm)
        .icon(IconName::ChevronsUpDown)
        .on_click(move |_, _: &mut Window, cx: &mut App| {
            // Gone with the tab: nothing to open.
            entity.update(cx, PullFilesView::toggle_picker).ok();
        });
    div()
        .debug_selector(|| "pull-files-commits".into())
        .flex_none()
        .min_w_0()
        .child(PopoverAnchor::new(button).popover(list))
        .into_any_element()
}

fn list(
    range: &CommitRange,
    commits: Option<&[PushedCommit]>,
    last_review: Option<&str>,
    unavailable: bool,
    entity: &WeakEntity<PullFilesView>,
    cx: &App,
) -> AnyElement {
    let colors = cx.theme().colors;
    let typography = cx.theme().typography.clone();
    let choose = |target: CommitRange| {
        let entity = entity.clone();
        move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
            entity
                .update(cx, |this, cx| this.set_range(target.clone(), cx))
                .ok();
        }
    };
    let row = |id: &'static str, text: String, checked: bool| {
        div()
            .id(id)
            .debug_selector(move || format!("{id}{}", if checked { " picked" } else { "" }))
            .flex()
            .items_center()
            .gap_2()
            .h(cx.theme().list_row_height())
            .px_2()
            .rounded(metrics::RADIUS_MD)
            .type_style(typography.md())
            .text_color(colors.text_primary)
            .hover_fill(colors.hover_panel)
            .when(checked, |row| row.bg(colors.accent_subtle))
            .child(text)
    };
    let mut surface = PopoverSurface::new().w(metrics::MENU_MAX_WIDTH).child(
        row(
            "pull-files-pick-all",
            "All commits".to_owned(),
            *range == CommitRange::All,
        )
        .on_click(choose(CommitRange::All)),
    );
    if let Some(oid) = last_review {
        surface = surface.child(
            row(
                "pull-files-pick-since",
                "Since your last review".to_owned(),
                matches!(range, CommitRange::Since(_)),
            )
            .on_click(choose(CommitRange::Since(oid.to_owned()))),
        );
    }
    if unavailable {
        return surface
            .child(
                div()
                    .debug_selector(|| "pull-files-pick-unavailable".into())
                    .px_2()
                    .py_1()
                    .type_style(typography.sm())
                    .text_color(colors.text_tertiary)
                    .child("Open this repository in Lycoris to pick commits."),
            )
            .into_any_element();
    }
    let commits: Vec<PushedCommit> = commits.map_or_default(<[PushedCommit]>::to_vec);
    let shown = range.clone();
    surface = surface.children(commits.iter().enumerate().map(|(index, commit)| {
        let picked = *range != CommitRange::All && included(range, &commits, index);
        let all = commits.clone();
        let current = shown.clone();
        let entity = entity.clone();
        div()
            .id(("pull-files-pick", index))
            .debug_selector(move || {
                format!(
                    "pull-files-pick-{index}{}",
                    if picked { " picked" } else { "" }
                )
            })
            .flex()
            .items_center()
            .gap_2()
            .h(cx.theme().list_row_height())
            .px_2()
            .rounded(metrics::RADIUS_MD)
            .hover_fill(colors.hover_panel)
            .when(picked, |row| row.bg(colors.accent_subtle))
            .on_mouse_down(MouseButton::Left, move |event: &MouseDownEvent, _, cx| {
                let shift = event.modifiers.shift;
                if let Some(target) = pick(&current, &all, index, shift) {
                    entity
                        .update(cx, |this, cx| this.set_range(target, cx))
                        .ok();
                }
            })
            .child(
                div()
                    .flex_none()
                    .font_family(typography.code_family.clone())
                    .type_style(typography.code_sm())
                    .text_color(colors.text_secondary)
                    .child(short_oid(&commit.oid)),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .type_style(typography.md())
                    .text_color(colors.text_primary)
                    .child(commit.headline.clone()),
            )
    }));
    surface.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commits() -> Vec<PushedCommit> {
        ["a1", "b2", "c3", "d4"]
            .into_iter()
            .map(|oid| PushedCommit {
                oid: format!("{oid}00000000000000000000000000000000000000")[..40].to_owned(),
                headline: format!("commit {oid}"),
                committed_at: chrono::DateTime::UNIX_EPOCH,
                author_name: None,
                author: None,
                checks: None,
                diffstat: None,
            })
            .collect()
    }

    #[test]
    fn a_click_picks_one_commit_and_shift_extends_to_a_range() {
        let commits = commits();
        let one = pick(&CommitRange::All, &commits, 2, false).unwrap();
        assert_eq!(one, CommitRange::One(commits[2].oid.clone()));
        let range = pick(&one, &commits, 0, true).unwrap();
        assert_eq!(
            range,
            CommitRange::Range {
                first: commits[0].oid.clone(),
                last: commits[2].oid.clone(),
            },
            "oldest first whichever way it was picked"
        );
        assert_eq!(label(&range, Some(&commits)), "3 commits");
        assert!(included(&range, &commits, 1) && !included(&range, &commits, 3));
        assert_eq!(
            pick(&range, &commits, 3, false).unwrap(),
            CommitRange::One(commits[3].oid.clone()),
            "a plain click starts over"
        );
    }
}
