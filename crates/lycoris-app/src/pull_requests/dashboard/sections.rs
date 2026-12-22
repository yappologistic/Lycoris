//! The dashboard's sections and how a section's rows are laid out: the four fixed searches,
//! then the user's saved queries, and the groupings of the user's own pull requests
//! ("Ready to merge", "Changes requested", "Checks failing", then the rest).

use lycoris_assets::IconName;
use lycoris_github::{DashboardSection, PullRow, PullSearch};
use lycoris_state::MyPullGroup;
use lycoris_store::SavedQuery;

/// One section of the dashboard: one search across every repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Section {
    /// A fixed section.
    Fixed(DashboardSection),
    /// A saved query: its position in `[[github.saved_queries]]`, name and search.
    Saved {
        /// Its index in the settings list.
        index: usize,
        /// Its title.
        name: String,
        /// The search text.
        query: String,
    },
}

impl Section {
    /// The fixed sections followed by `saved`, in order. Saved queries with an empty search
    /// are left out (they would list every pull request on GitHub).
    pub(crate) fn all(saved: &[SavedQuery]) -> Vec<Section> {
        DashboardSection::ALL
            .iter()
            .map(|section| Section::Fixed(*section))
            .chain(
                saved
                    .iter()
                    .enumerate()
                    .filter(|(_, query)| !query.query.trim().is_empty())
                    .map(|(index, query)| Section::Saved {
                        index,
                        name: query.name.clone(),
                        query: query.query.clone(),
                    }),
            )
            .collect()
    }

    /// The section's title.
    pub(crate) fn label(&self) -> String {
        match self {
            Section::Fixed(DashboardSection::ReviewRequested) => "Needs your review".to_owned(),
            Section::Fixed(DashboardSection::Mine) => "Yours".to_owned(),
            Section::Fixed(DashboardSection::Assigned) => "Assigned to you".to_owned(),
            Section::Fixed(DashboardSection::Mentioned) => "Mentioned".to_owned(),
            Section::Saved { name, query, .. } if name.trim().is_empty() => query.clone(),
            Section::Saved { name, .. } => name.clone(),
        }
    }

    /// The section's icon in the sections column.
    pub(crate) fn icon(&self) -> IconName {
        match self {
            Section::Fixed(DashboardSection::ReviewRequested) => IconName::Eye,
            Section::Fixed(DashboardSection::Mine) => IconName::GitPullRequest,
            Section::Fixed(DashboardSection::Assigned) => IconName::UserPlus,
            Section::Fixed(DashboardSection::Mentioned) => IconName::MessageSquare,
            Section::Saved { .. } => IconName::Bookmark,
        }
    }

    /// The section's search.
    pub(crate) fn search(&self) -> PullSearch {
        match self {
            Section::Fixed(section) => section.search(),
            Section::Saved { query, .. } => PullSearch::new().text(query),
        }
    }

    /// Whether the section lists the user's own pull requests, grouped by what blocks them.
    pub(crate) fn groups_mine(&self) -> bool {
        *self == Section::Fixed(DashboardSection::Mine)
    }

    /// What the empty section says.
    pub(crate) fn empty_text(&self) -> &'static str {
        match self {
            Section::Fixed(DashboardSection::ReviewRequested) => {
                "No pull requests are waiting for your review."
            }
            Section::Fixed(DashboardSection::Mine) => "You have no open pull requests.",
            Section::Fixed(DashboardSection::Assigned) => {
                "No open pull requests are assigned to you."
            }
            Section::Fixed(DashboardSection::Mentioned) => "No open pull requests mention you.",
            Section::Saved { .. } => "No pull requests match this query.",
        }
    }
}

/// One line of a section's list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Item {
    /// A grouping's heading and how many rows it holds.
    Heading(MyPullGroup, usize),
    /// The row at this index of the feed's rows.
    Row(usize),
}

/// The lines of a section with `rows`: in GitHub's order, or, for the user's own pull
/// requests, under the headings of their groups in [`MyPullGroup::ALL`] order (empty groups
/// left out).
pub(crate) fn items(rows: &[PullRow], grouped: bool) -> Vec<Item> {
    if !grouped {
        return (0..rows.len()).map(Item::Row).collect();
    }
    let mut items = Vec::with_capacity(rows.len() + MyPullGroup::ALL.len());
    for group in MyPullGroup::ALL {
        let members: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter(|(_, row)| MyPullGroup::of(row) == group)
            .map(|(index, _)| index)
            .collect();
        if !members.is_empty() {
            items.push(Item::Heading(group, members.len()));
            items.extend(members.into_iter().map(Item::Row));
        }
    }
    items
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone as _, Utc};
    use lycoris_github::{
        CheckCounts, ChecksSummary, PullState, RepoRef, ReviewDecision, RollupState,
    };

    use super::*;

    fn row(number: u64, decision: Option<ReviewDecision>, checks: Option<RollupState>) -> PullRow {
        PullRow {
            id: format!("PR_{number}"),
            repo: RepoRef::new("octo-org", "hello"),
            number,
            title: String::new(),
            state: PullState::Open,
            draft: false,
            url: String::new(),
            author: None,
            base: "main".to_owned(),
            head: "topic".to_owned(),
            head_sha: String::new(),
            head_repo: None,
            maintainer_can_modify: false,
            created_at: Utc.timestamp_opt(0, 0).unwrap(),
            updated_at: Utc.timestamp_opt(0, 0).unwrap(),
            review_decision: decision,
            comments: 0,
            labels: Vec::new(),
            label_count: 0,
            reviewers: Vec::new(),
            checks: checks.map(|state| ChecksSummary {
                state,
                counts: CheckCounts::default(),
            }),
            diffstat: None,
            stack: None,
        }
    }

    #[test]
    fn saved_queries_follow_the_fixed_sections_and_empty_ones_are_skipped() {
        let saved = [
            SavedQuery::new("Team", "is:open team-review-requested:octo-org/core"),
            SavedQuery::new("Nothing", "  "),
            SavedQuery::new("", "label:bug"),
        ];
        let sections = Section::all(&saved);
        let labels: Vec<String> = sections.iter().map(Section::label).collect();
        assert_eq!(
            labels,
            [
                "Needs your review",
                "Yours",
                "Assigned to you",
                "Mentioned",
                "Team",
                "label:bug"
            ]
        );
        assert_eq!(
            sections[5],
            Section::Saved {
                index: 2,
                name: String::new(),
                query: "label:bug".to_owned()
            },
            "the index points into the settings list"
        );
        assert_eq!(
            sections[4].search().query(),
            "is:pr is:open team-review-requested:octo-org/core archived:false sort:updated-desc"
        );
    }

    #[test]
    fn my_pull_requests_are_grouped_in_a_fixed_order() {
        let rows = [
            row(1, Some(ReviewDecision::ReviewRequired), None),
            row(
                2,
                Some(ReviewDecision::Approved),
                Some(RollupState::Success),
            ),
            row(3, Some(ReviewDecision::ChangesRequested), None),
            row(4, None, Some(RollupState::Failure)),
            row(5, Some(ReviewDecision::Approved), None),
        ];
        assert_eq!(
            items(&rows, true),
            [
                Item::Heading(MyPullGroup::ReadyToMerge, 2),
                Item::Row(1),
                Item::Row(4),
                Item::Heading(MyPullGroup::ChangesRequested, 1),
                Item::Row(2),
                Item::Heading(MyPullGroup::ChecksFailing, 1),
                Item::Row(3),
                Item::Heading(MyPullGroup::Waiting, 1),
                Item::Row(0),
            ]
        );
        assert_eq!(items(&rows[..2], false), [Item::Row(0), Item::Row(1)]);
        assert_eq!(items(&[], true), Vec::<Item>::new());
    }
}
