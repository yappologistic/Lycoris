//! Searching pull requests (list filters, the dashboard): [`PullSearch`] builds a query in
//! GitHub's issue search syntax, [`Client::search_pulls`] runs it and returns the same
//! [`PullRow`](crate::PullRow)s as the repository list.
//!
//! GraphQL `search(type: ISSUE)` has used GitHub's advanced issue search since 2025-09-04
//! (spaces between qualifiers mean AND, `OR` and parentheses group), and returns at most 1,000
//! results. Search has its own, stricter rate limits, so callers run it on focus, every few
//! minutes and when the user types, never in a tight loop.

use serde::{Deserialize, Serialize};

use crate::graphql::{GraphQlOperation, OperationKind};
use crate::older_servers::DocumentKind;
use crate::pulls_list::{Connection, PullPage};
use crate::repos::RepoRef;
use crate::{ApiError, Client};

/// A pull request search query, built from qualifiers and the user's own text.
///
/// Always includes `is:pr`, and sorts by most recent update unless the text asks for another
/// `sort:`. A search over several repositories leaves the archived ones out
/// (`archived:false`); one of a named repository does not, or an archived repository would seem
/// to have no pull requests. Values with spaces are quoted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PullSearch {
    terms: Vec<String>,
    text: String,
}

impl PullSearch {
    /// Every pull request in every repository the account can see.
    pub fn new() -> PullSearch {
        PullSearch::default()
    }

    /// Limits the search to `repo` (`repo:owner/name`).
    #[must_use]
    pub fn repo(self, repo: &RepoRef) -> PullSearch {
        self.qualifier("repo", &repo.to_string())
    }

    /// Only open pull requests (`is:open`).
    #[must_use]
    pub fn open(self) -> PullSearch {
        self.qualifier("is", "open")
    }

    /// Only closed or merged pull requests (`is:closed`).
    #[must_use]
    pub fn closed(self) -> PullSearch {
        self.qualifier("is", "closed")
    }

    /// Adds `key:value`, quoting `value` when it holds a space.
    #[must_use]
    pub fn qualifier(mut self, key: &str, value: &str) -> PullSearch {
        self.terms.push(format!("{key}:{}", quote(value)));
        self
    }

    /// Adds the user's own text verbatim: words and any qualifiers they typed.
    #[must_use]
    pub fn text(mut self, text: &str) -> PullSearch {
        let text = text.trim();
        if !text.is_empty() {
            if !self.text.is_empty() {
                self.text.push(' ');
            }
            self.text.push_str(text);
        }
        self
    }

    /// The query string to send.
    pub fn query(&self) -> String {
        let mut parts: Vec<&str> = vec!["is:pr"];
        parts.extend(self.terms.iter().map(String::as_str));
        if !self.text.is_empty() {
            parts.push(&self.text);
        }
        let has = |prefix: &str| {
            self.text
                .split_whitespace()
                .any(|word| word.to_ascii_lowercase().starts_with(prefix))
        };
        let names_a_repository =
            has("repo:") || self.terms.iter().any(|term| term.starts_with("repo:"));
        if !names_a_repository && !has("archived:") {
            parts.push("archived:false");
        }
        if !has("sort:") {
            parts.push("sort:updated-desc");
        }
        parts.join(" ")
    }
}

/// `value` as a qualifier value: quoted when it holds whitespace, with inner quotes dropped
/// (search syntax has no escape for them).
fn quote(value: &str) -> String {
    if value.chars().any(char::is_whitespace) {
        format!("\"{}\"", value.replace('"', ""))
    } else {
        value.to_owned()
    }
}

/// The sections of the pull request dashboard: one search each, across every
/// repository the account can see.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DashboardSection {
    /// Open pull requests waiting for my review (me or one of my teams).
    ReviewRequested,
    /// My open pull requests.
    Mine,
    /// Open pull requests assigned to me.
    Assigned,
    /// Open pull requests that mention me.
    Mentioned,
}

impl DashboardSection {
    /// Every section, in the order the dashboard shows them.
    pub const ALL: [DashboardSection; 4] = [
        DashboardSection::ReviewRequested,
        DashboardSection::Mine,
        DashboardSection::Assigned,
        DashboardSection::Mentioned,
    ];

    /// The section's search.
    pub fn search(self) -> PullSearch {
        let open = PullSearch::new().open();
        match self {
            DashboardSection::ReviewRequested => open.qualifier("review-requested", "@me"),
            DashboardSection::Mine => open.qualifier("author", "@me"),
            DashboardSection::Assigned => open.qualifier("assignee", "@me"),
            DashboardSection::Mentioned => open.qualifier("mentions", "@me"),
        }
    }
}

/// `SearchPullRequests` (`graphql/search_pulls.graphql`).
pub(crate) struct SearchPulls;

#[derive(Serialize)]
pub(crate) struct SearchVariables {
    search: String,
    after: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct SearchData {
    search: Connection,
}

impl GraphQlOperation for SearchPulls {
    const NAME: &'static str = "SearchPullRequests";
    const DOCUMENT: &'static str = include_str!("graphql/search_pulls.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = SearchVariables;
    type Data = SearchData;
}

/// `SearchPullRequestsBasic` (`graphql/search_pulls_basic.graphql`): [`SearchPulls`] for a
/// server whose schema refuses it.
struct SearchPullsBasic;

impl GraphQlOperation for SearchPullsBasic {
    const NAME: &'static str = "SearchPullRequestsBasic";
    const DOCUMENT: &'static str = include_str!("graphql/search_pulls_basic.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = SearchVariables;
    type Data = SearchData;
}

impl Client {
    /// One page (50) of the pull requests matching `search`, starting after `cursor` (the
    /// previous page's [`PullPage::next`]). Issues a query without `is:pr` would match are
    /// skipped. `total` is GitHub's match count, which search caps at 1,000 reachable results.
    #[tracing::instrument(skip_all)]
    pub async fn search_pulls(
        &self,
        search: &PullSearch,
        cursor: Option<&str>,
    ) -> Result<PullPage, ApiError> {
        let variables = SearchVariables {
            search: search.query(),
            after: cursor.map(str::to_owned),
        };
        let (data, _) = self
            .graphql_or_basic::<SearchPulls, SearchPullsBasic>(DocumentKind::PullRows, &variables)
            .await?;
        data.search.into_page(SearchPulls::NAME)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_search_of_no_named_repository_leaves_archived_ones_out() {
        assert_eq!(
            PullSearch::new().open().query(),
            "is:pr is:open archived:false sort:updated-desc"
        );
        let repo = RepoRef::new("cli", "cli");
        let scoped = "is:pr repo:cli/cli is:open sort:updated-desc";
        assert_eq!(PullSearch::new().repo(&repo).open().query(), scoped);
        let typed = PullSearch::new().text("repo:cli/cli is:open");
        assert_eq!(typed.query(), scoped);
    }

    #[test]
    fn the_users_text_follows_the_qualifiers_and_may_override_sort_and_archived() {
        let search = PullSearch::new()
            .closed()
            .text("  label:bug  fetch ")
            .text("");
        assert_eq!(
            search.query(),
            "is:pr is:closed label:bug  fetch archived:false sort:updated-desc"
        );
        assert_eq!(
            PullSearch::new()
                .text("Sort:created-asc archived:true")
                .query(),
            "is:pr Sort:created-asc archived:true"
        );
    }

    #[test]
    fn values_with_spaces_are_quoted() {
        assert_eq!(
            PullSearch::new()
                .qualifier("label", "good first \"issue\"")
                .query(),
            "is:pr label:\"good first issue\" archived:false sort:updated-desc"
        );
    }

    #[test]
    fn dashboard_sections_ask_about_me() {
        let queries: Vec<String> = DashboardSection::ALL
            .iter()
            .map(|section| section.search().query())
            .collect();
        assert_eq!(
            queries,
            [
                "is:pr is:open review-requested:@me archived:false sort:updated-desc",
                "is:pr is:open author:@me archived:false sort:updated-desc",
                "is:pr is:open assignee:@me archived:false sort:updated-desc",
                "is:pr is:open mentions:@me archived:false sort:updated-desc",
            ]
        );
    }
}
