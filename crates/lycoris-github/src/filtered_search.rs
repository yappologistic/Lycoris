//! Filtered lists: the first page of a pull request or issue search together
//! with how many items match the same filter open and closed, in one round trip
//! ([`Client::filtered_pulls`], [`Client::filtered_issues`]).
//!
//! github.com shows "Open 12 / Closed 340" over a filtered list; asking for the two counts
//! as aliases of the rows' own query keeps a filter to a single request (GraphQL `search`
//! with `first: 0` returns the count alone; checked against github.com on 2026-12-05, cost
//! 1–2). Later pages need no counts and go through [`Client::search_pulls`] and
//! [`Client::issue_search`] with the same query.
//!
//! The rows are the lists' own: each node decodes through [`PullRow`]'s and
//! [`IssueSummary`]'s cached-row decoders, so a filtered page caches and restores exactly
//! like an unfiltered one.

use serde::{Deserialize, Serialize};

use crate::client::FromBody as _;
use crate::graphql::{GraphQlOperation, OperationKind};
use crate::issues::{IssuePage, IssueSummary, RepoPermission};
use crate::older_servers::DocumentKind;
use crate::pulls_list::{CachedRow, PullPage, PullRow};
use crate::{ApiError, Client};

/// The three searches of one filtered list: the rows' own, and the same filter with the
/// state replaced by open and by closed.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FilteredQueries {
    /// The search whose first page is listed (with its state and `sort:`).
    pub rows: String,
    /// The same filter over open items.
    pub open: String,
    /// The same filter over closed items (for pull requests, merged ones included).
    pub closed: String,
}

/// How many items match a filter in each state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StateCounts {
    /// Open items.
    pub open: u64,
    /// Closed items (for pull requests, merged ones included).
    pub closed: u64,
}

/// `FilteredPullRequests` (`graphql/filtered_pulls.graphql`).
struct FilteredPulls;

/// `FilteredIssues` (`graphql/filtered_issues.graphql`).
struct FilteredIssues;

/// `FilteredIssuesBasic` (`graphql/filtered_issues_basic.graphql`): the same list for a host
/// whose schema refused a full issue document (`issues.rs`, "Older servers").
struct FilteredIssuesBasic;

#[derive(Serialize)]
struct PullVariables {
    search: String,
    open: String,
    closed: String,
}

#[derive(Serialize)]
struct IssueVariables {
    query: String,
    open: String,
    closed: String,
}

#[derive(Deserialize)]
struct Data {
    search: Connection,
    open: Count,
    closed: Count,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Connection {
    issue_count: u64,
    page_info: PageInfo,
    /// Kept as JSON: each node is cached verbatim, and a search may return other types.
    nodes: Vec<Option<serde_json::Value>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    end_cursor: Option<String>,
    has_next_page: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Count {
    issue_count: u64,
}

impl Data {
    fn counts(&self) -> StateCounts {
        StateCounts {
            open: self.open.issue_count,
            closed: self.closed.issue_count,
        }
    }
}

impl Connection {
    /// The cursor of the next page; `None` on the last.
    fn next(&self) -> Option<String> {
        self.page_info
            .end_cursor
            .clone()
            .filter(|_| self.page_info.has_next_page)
    }

    /// The nodes of GraphQL type `typename`; anything else a search returned (the other
    /// kind of item, a null node) is skipped.
    fn nodes_of(&mut self, typename: &str) -> Vec<serde_json::Value> {
        std::mem::take(&mut self.nodes)
            .into_iter()
            .flatten()
            .filter(|node| {
                node.get("__typename").and_then(serde_json::Value::as_str) == Some(typename)
            })
            .collect()
    }
}

impl GraphQlOperation for FilteredPulls {
    const NAME: &'static str = "FilteredPullRequests";
    const DOCUMENT: &'static str = include_str!("graphql/filtered_pulls.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = PullVariables;
    type Data = Data;
}

/// [`FilteredPulls`] for a server whose schema refuses it.
struct FilteredPullsBasic;

impl GraphQlOperation for FilteredPullsBasic {
    const NAME: &'static str = "FilteredPullRequestsBasic";
    const DOCUMENT: &'static str = include_str!("graphql/filtered_pulls_basic.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = PullVariables;
    type Data = Data;
}

impl GraphQlOperation for FilteredIssues {
    const NAME: &'static str = "FilteredIssues";
    const DOCUMENT: &'static str = include_str!("graphql/filtered_issues.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = IssueVariables;
    type Data = Data;
}

impl GraphQlOperation for FilteredIssuesBasic {
    const NAME: &'static str = "FilteredIssuesBasic";
    const DOCUMENT: &'static str = include_str!("graphql/filtered_issues_basic.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = IssueVariables;
    type Data = Data;
}

impl Client {
    /// The first page (50) of the pull requests matching `queries.rows`, with the counts of
    /// `queries.open` and `queries.closed`. Each query is a full search string, `is:pr`
    /// included (a [`PullSearch`](crate::PullSearch)'s `query`). One GraphQL call.
    #[tracing::instrument(skip_all)]
    pub async fn filtered_pulls(
        &self,
        queries: &FilteredQueries,
    ) -> Result<(PullPage, StateCounts), ApiError> {
        let (mut data, _) = self
            .graphql_or_basic::<FilteredPulls, FilteredPullsBasic>(
                DocumentKind::PullRows,
                &PullVariables {
                    search: queries.rows.clone(),
                    open: queries.open.clone(),
                    closed: queries.closed.clone(),
                },
            )
            .await?;
        let counts = data.counts();
        let mut rows = Vec::new();
        for node in data.search.nodes_of("PullRequest") {
            let body = serde_json::to_vec(&node).map_err(|source| ApiError::Decode {
                route: FilteredPulls::NAME,
                source,
            })?;
            rows.push(CachedRow {
                row: PullRow::from_body(&body)?,
                body: body.into(),
            });
        }
        let page = PullPage {
            rows,
            total: data.search.issue_count,
            next: data.search.next(),
        };
        Ok((page, counts))
    }

    /// The first page (50) of the issues matching `queries.rows`, with the counts of
    /// `queries.open` and `queries.closed`. Each query is a full search string, `repo:` and
    /// `is:issue` included (an [`IssueSearch`](crate::IssueSearch)'s `github_query`). One
    /// GraphQL call (two the first time an older server refuses the full document; see
    /// `issues.rs`, "Older servers"). As for any search page, the repository's settings and
    /// the viewer's permission are not part of the answer.
    #[tracing::instrument(skip_all)]
    pub async fn filtered_issues(
        &self,
        queries: &FilteredQueries,
    ) -> Result<(IssuePage, StateCounts), ApiError> {
        let (mut data, _) = self
            .graphql_or_basic::<FilteredIssues, FilteredIssuesBasic>(
                DocumentKind::IssueRows,
                &IssueVariables {
                    query: queries.rows.clone(),
                    open: queries.open.clone(),
                    closed: queries.closed.clone(),
                },
            )
            .await?;
        let counts = data.counts();
        let mut issues = Vec::new();
        let mut rows = Vec::new();
        for node in data.search.nodes_of("Issue") {
            let row = node.to_string();
            issues.push(IssueSummary::from_row_json(&row)?);
            rows.push(row);
        }
        let page = IssuePage {
            issues,
            total: data.search.issue_count,
            next: data.search.next(),
            has_issues_enabled: true,
            permission: RepoPermission::None,
            rows,
        };
        Ok((page, counts))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The text of `fragment <name>` in `document`: from the keyword to its closing brace
    /// at the start of a line.
    fn fragment<'a>(document: &'a str, name: &str) -> &'a str {
        let start = document
            .find(&format!("fragment {name}"))
            .unwrap_or_else(|| panic!("no fragment {name}"));
        let end = document[start..].find("\n}\n").expect("the fragment ends") + start;
        &document[start..end]
    }

    #[test]
    fn the_row_fragments_are_the_lists_own() {
        assert_eq!(
            fragment(FilteredPulls::DOCUMENT, "PullRowFields"),
            fragment(
                include_str!("graphql/search_pulls.graphql"),
                "PullRowFields"
            ),
            "a filtered row must decode and cache like a searched one"
        );
        assert_eq!(
            fragment(FilteredIssues::DOCUMENT, "IssueRow"),
            fragment(include_str!("graphql/issue_search.graphql"), "IssueRow"),
        );
        assert_eq!(
            fragment(FilteredIssuesBasic::DOCUMENT, "IssueRow"),
            fragment(
                include_str!("graphql/issue_search_basic.graphql"),
                "IssueRow"
            ),
            "the basic documents' rows match too"
        );
    }
}
