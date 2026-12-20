//! What the issue list's own rows say about its filter: [`IssueFacts`] for
//! [`SearchQuery`]'s rules, and whether a whole list answers a filter with no search
//! ([`answers_locally`]).
//!
//! The list uses its rows as the pull request list does
//! ([`crate::screens::pull_requests::list::filter`]): between a keystroke and GitHub's
//! answer the rows shown lose only those the filter certainly excludes
//! ([`SearchQuery::may_match`]), and a filter whose every term the rows judge exactly is
//! applied in the same frame without asking GitHub, when the tab's whole list is loaded.

use lycoris_github::{Actor, Facts, IssueSummary, SearchQuery, Sort, SortChoice, Verdict};

use crate::screens::pull_requests::list::filter_bar::Seen;

/// How many labels a row carries at most: one with this many may have more.
const ROW_LABELS: usize = 10;

/// How many assignees a row carries at most: one with this many may have more.
const ROW_ASSIGNEES: usize = 5;

/// What a loaded issue row says about a filter's terms.
///
/// A row carries its author, its first ten labels, its first five assignees, its milestone
/// and its issue type (`type:Bug`), but not who is mentioned or its linked pull
/// requests: terms about those are [`Verdict::Unknown`], left to GitHub.
#[derive(Clone, Copy, Debug)]
pub(crate) struct IssueFacts<'a> {
    /// The row.
    pub(crate) issue: &'a IssueSummary,
    /// The signed-in login `@me` stands for, when known.
    pub(crate) viewer: Option<&'a str>,
}

impl IssueFacts<'_> {
    /// Whether `value` (a login, or `@me`) names one of `actors`. A miss among a list the
    /// row may carry only part of (`partial`) is not a no.
    fn names<'a>(
        &self,
        value: &str,
        mut actors: impl Iterator<Item = &'a Actor>,
        partial: bool,
    ) -> Verdict {
        let login = if value == "@me" {
            match self.viewer {
                Some(viewer) => viewer,
                None => return Verdict::Unknown,
            }
        } else {
            value
        };
        match (
            actors.any(|actor| actor.login.eq_ignore_ascii_case(login)),
            partial,
        ) {
            (true, _) => Verdict::Holds,
            (false, true) => Verdict::Unknown,
            (false, false) => Verdict::Fails,
        }
    }
}

impl Facts for IssueFacts<'_> {
    fn qualifier(&self, key: &str, value: &str) -> Verdict {
        let issue = self.issue;
        match key {
            "author" => self.names(value, issue.author.iter(), false),
            "assignee" => self.names(
                value,
                issue.assignees.iter(),
                issue.assignees.len() >= ROW_ASSIGNEES,
            ),
            "label" => {
                let has = issue
                    .labels
                    .iter()
                    .any(|label| label.name.eq_ignore_ascii_case(value));
                match (has, issue.labels.len() >= ROW_LABELS) {
                    (true, _) => Verdict::Holds,
                    (false, true) => Verdict::Unknown,
                    (false, false) => Verdict::Fails,
                }
            }
            "milestone" => Verdict::of(
                issue
                    .milestone
                    .as_ref()
                    .is_some_and(|milestone| milestone.eq_ignore_ascii_case(value)),
            ),
            "no" => match value {
                "label" => Verdict::of(issue.labels.is_empty()),
                "assignee" => Verdict::of(issue.assignees.is_empty()),
                "milestone" => Verdict::of(issue.milestone.is_none()),
                _ => Verdict::Unknown,
            },
            "is" | "state" | "type" => match value {
                "issue" => Verdict::Holds,
                "pr" => Verdict::Fails,
                "open" => Verdict::of(issue.state.is_open()),
                "closed" => Verdict::of(!issue.state.is_open()),
                // Any other type is an issue type, which the row names.
                _ if key == "type" => Verdict::of(
                    issue
                        .issue_type
                        .as_ref()
                        .is_some_and(|kind| kind.name.eq_ignore_ascii_case(value)),
                ),
                _ => Verdict::Unknown,
            },
            _ => Verdict::Unknown,
        }
    }

    fn shows(&self, word: &str) -> bool {
        let issue = self.issue;
        let number = word.strip_prefix('#').unwrap_or(word);
        issue.number.to_string() == number
            || issue.title.to_lowercase().contains(word)
            || issue
                .author
                .as_ref()
                .is_some_and(|author| author.login.to_lowercase().contains(word))
    }
}

/// Whether the loaded `issues`, when they are the tab's whole list, answer `query` exactly:
/// it names no state of its own, keeps the list's order (most recently updated first), and
/// every term is one each row judges ([`SearchQuery::decides`]). An empty query is not a
/// filter and needs no answer.
pub(crate) fn answers_locally<'a>(
    query: &SearchQuery,
    issues: impl IntoIterator<Item = &'a IssueSummary>,
    viewer: Option<&str>,
) -> bool {
    if query.is_empty() || query.state().is_some() {
        return false;
    }
    let in_order = matches!(
        query.sort(),
        SortChoice::Default | SortChoice::Menu(Sort::RecentlyUpdated)
    );
    in_order
        && issues
            .into_iter()
            .all(|issue| query.decides(&IssueFacts { issue, viewer }).is_some())
}

/// What `issues` offer the filter menus: their authors and assignees, labels and
/// milestones.
pub(crate) fn seen<'a>(issues: impl IntoIterator<Item = &'a IssueSummary>) -> Seen {
    let mut seen = Seen::default();
    for issue in issues {
        seen.people.extend(
            issue
                .author
                .iter()
                .chain(&issue.assignees)
                .map(|actor| actor.login.clone()),
        );
        seen.labels.extend(
            issue
                .labels
                .iter()
                .map(|label| (label.name.clone(), label.color.clone())),
        );
        if let Some(milestone) = &issue.milestone
            && !seen.milestones.contains(milestone)
        {
            seen.milestones.push(milestone.clone());
        }
    }
    seen.people.sort();
    seen.people.dedup();
    seen.labels.sort();
    seen.labels.dedup();
    seen
}

#[cfg(test)]
mod tests {
    use chrono::{TimeZone as _, Utc};
    use lycoris_github::{IssueState, IssueType, IssueTypeColor, Label};

    use super::*;

    fn actor(login: &str) -> Actor {
        Actor {
            login: login.to_owned(),
            avatar_url: String::new(),
            is_bot: false,
        }
    }

    fn issue(number: u64, author: &str, labels: &[&str], assignees: &[&str]) -> IssueSummary {
        IssueSummary {
            number,
            database_id: None,
            title: "Fetch backs off".to_owned(),
            url: String::new(),
            state: IssueState::Open,
            author: Some(actor(author)),
            labels: labels
                .iter()
                .map(|name| Label {
                    name: (*name).to_owned(),
                    color: "d73a4a".to_owned(),
                    description: None,
                })
                .collect(),
            assignees: assignees.iter().map(|login| actor(login)).collect(),
            comments: 0,
            milestone: Some("v2".to_owned()),
            sub_issues: None,
            issue_type: None,
            created_at: Utc.timestamp_opt(1_764_000_000, 0).unwrap(),
            updated_at: Utc.timestamp_opt(1_764_000_000, 0).unwrap(),
        }
    }

    fn decides(issue: &IssueSummary, text: &str) -> Option<bool> {
        SearchQuery::parse(text).decides(&IssueFacts {
            issue,
            viewer: Some("ines"),
        })
    }

    #[test]
    fn a_row_decides_what_it_carries_in_full() {
        let bug = issue(231, "mkovac", &["bug"], &["Ines"]);
        assert_eq!(decides(&bug, "label:bug assignee:@me"), Some(true));
        assert_eq!(decides(&bug, "author:@me"), Some(false));
        assert_eq!(decides(&bug, "-label:docs milestone:V2"), Some(true));
        assert_eq!(decides(&bug, "no:milestone"), Some(false));
        assert_eq!(decides(&bug, "no:assignee"), Some(false));
        assert_eq!(decides(&bug, "is:open is:issue"), Some(true));
        assert_eq!(decides(&bug, "type:issue"), Some(true));
        assert_eq!(decides(&bug, "type:Bug"), Some(false), "an untyped row");
        let typed = IssueSummary {
            issue_type: Some(IssueType {
                name: "Bug".to_owned(),
                color: IssueTypeColor::Red,
            }),
            ..bug.clone()
        };
        assert_eq!(decides(&typed, "type:bug"), Some(true));
        assert_eq!(decides(&typed, "type:\"Feature request\""), Some(false));
        assert_eq!(decides(&bug, "mentions:ines"), None, "not on a row");
        assert_eq!(decides(&bug, "linked:pr"), None);
        assert_eq!(decides(&bug, "backs"), None, "GitHub searches bodies too");
        let crowded = issue(232, "mkovac", &[], &["a", "b", "c", "d", "e"]);
        assert_eq!(
            decides(&crowded, "assignee:ines"),
            None,
            "a sixth assignee would not be on the row"
        );
        assert_eq!(decides(&crowded, "assignee:C"), Some(true));
    }

    #[test]
    fn a_row_previews_until_github_answers() {
        let bug = issue(231, "mkovac", &["bug"], &[]);
        let may = |text: &str| {
            SearchQuery::parse(text).may_match(&IssueFacts {
                issue: &bug,
                viewer: None,
            })
        };
        assert!(may("label:bug #231 FETCH"));
        assert!(
            may("mentions:ines assignee:@me"),
            "unknown terms keep the row"
        );
        assert!(!may("label:docs"));
        assert!(!may("-author:MKOVAC"));
        assert!(!may("scheduler"));
    }

    #[test]
    fn a_whole_list_answers_a_filter_in_its_own_order() {
        let issues = [
            issue(1, "mkovac", &["bug"], &[]),
            issue(2, "ines", &[], &["mkovac"]),
        ];
        let local = |text: &str| answers_locally(&SearchQuery::parse(text), &issues, None);
        assert!(local("label:bug"));
        assert!(local("no:assignee sort:updated-desc"));
        assert!(
            !local("label:bug sort:created-asc"),
            "another order is GitHub's"
        );
        assert!(
            !local("label:bug is:closed"),
            "another state is another list"
        );
        assert!(!local("assignee:@me"), "the viewer is not known");
        assert!(!local(""));
    }

    #[test]
    fn the_rows_offer_their_people_labels_and_milestones_once() {
        let seen = seen(&[
            issue(1, "mkovac", &["bug"], &["ines"]),
            issue(2, "ines", &["bug"], &[]),
        ]);
        assert_eq!(seen.people, ["ines", "mkovac"]);
        assert_eq!(seen.labels, [("bug".to_owned(), "d73a4a".to_owned())]);
        assert_eq!(seen.milestones, ["v2"]);
    }
}
