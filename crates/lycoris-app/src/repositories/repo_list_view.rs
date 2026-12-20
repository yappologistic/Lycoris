//! The user's GitHub repositories as the clone dialog and the first-run screen
//! list them: one [`RepoList`] per host for the whole run, so a second opening shows what
//! the first one fetched while a refresh streams in, and the row they draw.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use gpui::{AnyElement, App, AppContext as _, Entity, Global, IntoElement, SharedString};
use lycoris_assets::IconName;
use lycoris_github::RepoSummary;
use lycoris_state::{RepoList, RepoListState};
use lycoris_theme::{ActiveTheme as _, metrics};
use lycoris_ui::{Icon, ListRow, RowSelection, Surface};

use crate::AppState;

/// The lists made this run, by host.
#[derive(Default)]
struct Lists(HashMap<String, Entity<RepoList>>);

impl Global for Lists {}

/// The repository list of `host`, refreshed from GitHub unless a refresh is running or
/// finished within this run.
pub(crate) fn repo_list(host: &str, cx: &mut App) -> Entity<RepoList> {
    let existing = cx
        .try_global::<Lists>()
        .and_then(|lists| lists.0.get(host).cloned());
    let list = existing.unwrap_or_else(|| {
        let state = AppState::global(cx);
        let (session, cache) = (state.session.clone(), state.cache.clone());
        let list = cx.new(|cx| RepoList::new(host.to_owned(), session, cache, cx));
        cx.default_global::<Lists>()
            .0
            .insert(host.to_owned(), list.clone());
        list
    });
    if matches!(
        list.read(cx).state(),
        RepoListState::Cached | RepoListState::Failed(_)
    ) {
        list.update(cx, RepoList::refresh);
    }
    list
}

/// A row for `repo`: its `owner/name`, a lock when it is private, and when it was last
/// pushed to.
pub(crate) fn repo_row(
    id: impl Into<gpui::ElementId>,
    repo: &RepoSummary,
    selected: bool,
    now: DateTime<Utc>,
    cx: &App,
) -> ListRow {
    let colors = cx.theme().colors;
    let mut row = ListRow::new(id)
        .surface(Surface::Raised)
        .icon(IconName::Folder)
        .label(repo.full_name.to_string());
    if let Some(pushed) = repo.pushed_at {
        row = row.secondary(updated(pushed, now));
    }
    if repo.private {
        row = row.trailing(
            Icon::new(IconName::Lock)
                .size(metrics::ICON_SM)
                .color(colors.text_tertiary),
        );
    }
    row.selection(if selected {
        RowSelection::Focused
    } else {
        RowSelection::None
    })
}

/// "Updated 3 days ago": how long ago `pushed` was, in the largest whole unit.
pub(crate) fn updated(pushed: DateTime<Utc>, now: DateTime<Utc>) -> SharedString {
    let age = now.signed_duration_since(pushed);
    let (count, unit) = if age.num_days() >= 365 {
        (age.num_days() / 365, "year")
    } else if age.num_days() >= 30 {
        (age.num_days() / 30, "month")
    } else if age.num_days() >= 1 {
        (age.num_days(), "day")
    } else if age.num_hours() >= 1 {
        (age.num_hours(), "hour")
    } else if age.num_minutes() >= 1 {
        (age.num_minutes(), "minute")
    } else {
        return "Updated just now".into();
    };
    let plural = if count == 1 { "" } else { "s" };
    format!("Updated {count} {unit}{plural} ago").into()
}

/// What a list in `state` with `shown` rows says instead of rows, if anything.
pub(crate) fn list_message(
    state: &RepoListState,
    shown: usize,
    filtered: bool,
) -> Option<AnyElement> {
    let text: SharedString = match (state, shown) {
        (RepoListState::Failed(message), _) => message.clone().into(),
        (_, 0) if filtered => "No repository matches the filter".into(),
        (RepoListState::Loading | RepoListState::Cached, 0) => "Loading your repositories…".into(),
        (RepoListState::Loaded(_), 0) => "Your account has no repositories yet".into(),
        _ => return None,
    };
    Some(text.into_any_element())
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone as _;

    use super::*;

    #[test]
    fn ages_read_in_the_largest_whole_unit() {
        let now = Utc.with_ymd_and_hms(2026, 6, 1, 12, 0, 0).single();
        let Some(now) = now else {
            panic!("a valid date");
        };
        let ago = |seconds: i64| updated(now - chrono::Duration::seconds(seconds), now);
        assert_eq!(ago(20), "Updated just now");
        assert_eq!(ago(60), "Updated 1 minute ago");
        assert_eq!(ago(3 * 3600), "Updated 3 hours ago");
        assert_eq!(ago(2 * 86_400), "Updated 2 days ago");
        assert_eq!(ago(65 * 86_400), "Updated 2 months ago");
        assert_eq!(ago(800 * 86_400), "Updated 2 years ago");
    }
}
