//! Search across repositories: [`Client::search_items`] reads one page
//! of the issues and pull requests matching a query in GitHub's search syntax, mixed, each
//! naming its repository.
//!
//! The query text is the user's, sent as written: `lycoris_github::SearchQuery` parses and
//! edits it, and GitHub decides what it means. One page is one GraphQL read
//! (`search(type: ISSUE_ADVANCED)`, 50 results). GitHub's search has its own rate limit (30
//! requests a minute), so callers pace their requests.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::graphql::{GraphQlOperation, OperationKind};
use crate::hovercards::ItemKind;
use crate::issues::IssueState;
use crate::pulls::PullState;
use crate::repos::RepoRef;
use crate::timeline::{Actor, CloseReason};
use crate::{ApiError, Client};

/// One search result: an issue or a pull request of some repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchItem {
    /// The repository it is in.
    pub repo: RepoRef,
    /// Its number in that repository.
    pub number: u64,
    /// Its title.
    pub title: String,
    /// Its page on GitHub.
    pub url: String,
    /// Issue or pull request, and its state.
    pub kind: ItemKind,
    /// The author; `None` for a deleted account.
    pub author: Option<Actor>,
    /// When it last changed.
    pub updated_at: DateTime<Utc>,
    /// How many comments it has.
    pub comments: u64,
}

/// One page of search results.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SearchItemsPage {
    /// How many items match in all. Search reaches the first 1,000 of them.
    pub total: u64,
    /// The page's results, in GitHub's order (best match unless the query sorts).
    pub items: Vec<SearchItem>,
    /// The cursor of the next page, when there is one.
    pub next: Option<String>,
}

/// `SearchItems` (`graphql/search_items.graphql`).
struct SearchItems;

#[derive(Serialize)]
struct Variables {
    query: String,
    after: Option<String>,
}

#[derive(Deserialize)]
struct Data {
    search: Search,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Search {
    issue_count: u64,
    page_info: PageInfo,
    /// `null` for a result the account can no longer see.
    nodes: Vec<Option<Node>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    end_cursor: Option<String>,
    has_next_page: bool,
}

/// The members of the search union this query selects, told apart by `__typename`; any
/// other member (there is none for this search type today) is skipped.
#[derive(Deserialize)]
#[serde(tag = "__typename")]
enum Node {
    Issue(WireIssue),
    PullRequest(WirePull),
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireIssue {
    #[serde(flatten)]
    common: Common,
    issue_state: WireIssueState,
    state_reason: Option<CloseReason>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WirePull {
    #[serde(flatten)]
    common: Common,
    pull_state: WirePullState,
    is_draft: bool,
}

/// What both kinds of result carry.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Common {
    number: u64,
    title: String,
    url: String,
    updated_at: DateTime<Utc>,
    author: Option<Actor>,
    repository: WireRepository,
    comments: Count,
}

#[derive(Deserialize)]
struct WireRepository {
    name: String,
    owner: Owner,
}

#[derive(Deserialize)]
struct Owner {
    login: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Count {
    total_count: u64,
}

/// GraphQL's `IssueState`. An unknown state reads as closed, like the other state mappings
/// of this crate.
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum WireIssueState {
    Open,
    #[serde(other)]
    Closed,
}

/// GraphQL's `PullRequestState`. An unknown state reads as closed.
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum WirePullState {
    Open,
    Merged,
    #[serde(other)]
    Closed,
}

impl GraphQlOperation for SearchItems {
    const NAME: &'static str = "SearchItems";
    const DOCUMENT: &'static str = include_str!("graphql/search_items.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = Variables;
    type Data = Data;
}

impl Common {
    fn into_item(self, kind: ItemKind) -> SearchItem {
        SearchItem {
            repo: RepoRef::new(self.repository.owner.login, self.repository.name),
            number: self.number,
            title: self.title,
            url: self.url,
            kind,
            author: self.author,
            updated_at: self.updated_at,
            comments: self.comments.total_count,
        }
    }
}

impl Node {
    fn into_item(self) -> Option<SearchItem> {
        match self {
            Node::Issue(issue) => {
                let state = match issue.issue_state {
                    WireIssueState::Open => IssueState::Open,
                    WireIssueState::Closed => IssueState::Closed(
                        issue
                            .state_reason
                            .filter(|reason| !matches!(reason, CloseReason::Reopened)),
                    ),
                };
                Some(issue.common.into_item(ItemKind::Issue(state)))
            }
            Node::PullRequest(pull) => {
                let state = match pull.pull_state {
                    WirePullState::Open => PullState::Open,
                    WirePullState::Merged => PullState::Merged,
                    WirePullState::Closed => PullState::Closed,
                };
                let draft = pull.is_draft && state == PullState::Open;
                Some(
                    pull.common
                        .into_item(ItemKind::PullRequest { state, draft }),
                )
            }
            Node::Other => None,
        }
    }
}

impl Client {
    /// One page (50) of the issues and pull requests matching `query` (GitHub's search
    /// syntax, as typed), starting after `cursor` (the previous page's
    /// [`SearchItemsPage::next`]). A query GitHub cannot parse is an [`ApiError`] carrying
    /// its message.
    #[tracing::instrument(skip_all)]
    pub async fn search_items(
        &self,
        query: &str,
        cursor: Option<&str>,
    ) -> Result<SearchItemsPage, ApiError> {
        let variables = Variables {
            query: query.to_owned(),
            after: cursor.map(str::to_owned),
        };
        let data = self.graphql::<SearchItems>(&variables).await?;
        let search = data.search;
        Ok(SearchItemsPage {
            total: search.issue_count,
            items: search
                .nodes
                .into_iter()
                .flatten()
                .filter_map(Node::into_item)
                .collect(),
            next: search
                .page_info
                .end_cursor
                .filter(|_| search.page_info.has_next_page),
        })
    }
}
