//! Open pull requests as list rows: the branch switcher's Pull requests tab
//! draws them, filters them and acts on them with these.

use gpui::{App, ElementId, Entity, ParentElement as _, Styled as _, Task, div};
use lycoris_github::PullSummary;
use lycoris_state::{OpenPullsState, RepoSnapshot, RepositoryModel};
use lycoris_theme::{ActiveTheme as _, Typography, metrics};
use lycoris_ui::{Icon, ListRow, RowSelection, StyledExt as _, Surface};

use super::checkout;
use super::checks::rollup_icon;
use super::context::{GitHubRepo, github_repo};
use super::indicator::pull_look;

/// The GitHub repository whose open pull requests the switcher lists: `snapshot`'s, when
/// there is an account for its host.
pub(crate) fn listed_repo(snapshot: &RepoSnapshot, cx: &App) -> Option<GitHubRepo> {
    github_repo(snapshot).filter(|github| github.has_account(cx))
}

/// Whether `pull` matches the lower-case `needle`: its number (`#12` or `12`), title, author
/// or head branch.
pub(crate) fn matches(pull: &PullSummary, needle: &str) -> bool {
    let needle = needle.trim();
    if needle.is_empty() {
        return true;
    }
    let number = needle.strip_prefix('#').unwrap_or(needle);
    pull.number.to_string() == number
        || pull.title.to_lowercase().contains(needle)
        || pull.head.branch.to_lowercase().contains(needle)
        || pull
            .author
            .as_deref()
            .is_some_and(|author| author.to_lowercase().contains(needle))
}

/// A pull request row: its state icon, its title with the head branch (in the code font)
/// after it, then its number and its checks' state icon as the trailing column. Columns, not
/// a dot-joined meta string; the checks' state has its own shape, not only a colour.
/// The author is left out to keep the row short; filtering still finds it.
pub(crate) fn pull_row(
    id: impl Into<ElementId>,
    pull: &PullSummary,
    selection: RowSelection,
    cx: &App,
) -> ListRow {
    let theme = cx.theme();
    let colors = theme.colors;
    let (icon, tone) = pull_look(pull);
    let checks = pull.checks.map(|state| {
        let (icon, color) = rollup_icon(state, &colors);
        Icon::new(icon).size(metrics::ICON_SM).color(color)
    });
    ListRow::new(id)
        .surface(Surface::Raised)
        .leading(
            Icon::new(icon)
                .size(metrics::ICON_SM)
                .color(tone.color(&colors)),
        )
        .label(pull.title.clone())
        .secondary(pull.head.branch.clone())
        .code_secondary()
        .trailing(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .font_family(theme.typography.code_family.clone())
                        .type_style(theme.typography.code_sm())
                        .font_features(Typography::tabular_features())
                        .text_color(colors.text_secondary)
                        .child(format!("#{}", pull.number)),
                )
                .children(checks),
        )
        .selection(selection)
}

/// Checks out `pull` of the active repository (see [`checkout`]).
pub(crate) fn check_out(
    model: &Entity<RepositoryModel>,
    pull: &PullSummary,
    cx: &mut App,
) -> Task<()> {
    let Some(github) = model
        .read(cx)
        .snapshot()
        .and_then(|snapshot| listed_repo(snapshot, cx))
    else {
        return Task::ready(());
    };
    checkout::checkout(model, &github, pull, cx)
}

/// The note the empty tab shows.
pub(crate) fn empty_text(state: &OpenPullsState, filtered: bool) -> String {
    match state {
        _ if filtered => "No pull requests match.".to_owned(),
        OpenPullsState::Loading | OpenPullsState::Cached => "Loading pull requests…".to_owned(),
        OpenPullsState::Retrying => "Retrying…".to_owned(),
        OpenPullsState::Failed(reason) => reason.clone(),
        OpenPullsState::Loaded(_) => "No open pull requests.".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lycoris_github::{PullHead, PullState};

    #[test]
    fn pull_requests_match_by_number_title_branch_or_author() {
        let pull = PullSummary {
            number: 12,
            title: "Back off fetches".to_owned(),
            state: PullState::Open,
            draft: false,
            url: String::new(),
            author: Some("mkovac".to_owned()),
            base: "main".to_owned(),
            head: PullHead {
                branch: "fetch-scheduler".to_owned(),
                sha: String::new(),
                repo: None,
            },
            updated_at: chrono::DateTime::default(),
            maintainer_can_modify: None,
            review_decision: None,
            checks: None,
        };
        for needle in ["", "#12", "12", "back off", "scheduler", "kovac"] {
            assert!(matches(&pull, needle), "{needle}");
        }
        assert!(!matches(&pull, "1"));
        assert!(!matches(&pull, "merge"));
    }

    /// The empty tab never shows an error while GitHub is still being asked: a quiet retry
    /// says so, and only a refresh that gave up shows its reason.
    #[test]
    fn the_empty_tab_says_where_the_list_stands() {
        let failed = OpenPullsState::Failed("GitHub isn't answering right now.".to_owned());
        for (state, text) in [
            (OpenPullsState::Cached, "Loading pull requests…"),
            (OpenPullsState::Loading, "Loading pull requests…"),
            (OpenPullsState::Retrying, "Retrying…"),
            (failed.clone(), "GitHub isn't answering right now."),
            (
                OpenPullsState::Loaded(chrono::DateTime::default()),
                "No open pull requests.",
            ),
        ] {
            assert_eq!(empty_text(&state, false), text);
        }
        assert_eq!(empty_text(&failed, true), "No pull requests match.");
    }
}
