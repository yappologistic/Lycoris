//! Pull requests: [`PullSummary`] for the branch indicator and the branch switcher, creating
//! one ([`NewPull`]), requesting reviewers, the body template and the reviewer candidates:
//! people ([`Client::collaborators`]) and teams ([`Client::reviewer_teams`]).
//! The detail view's reads and writes live in [`detail`].

mod detail;

pub use detail::reverted_pull_number;
pub use detail::{AuthorAssociation, MAX_REVIEW_COMMENT_PAGES_TOTAL};
pub use detail::{
    Conversation, MAX_TIMELINE_PAGES, PullDetail, PullPermissions, PullStateChange, PullUpdate,
    Reviewer, ReviewerState, Subscription, SuggestedReviewer,
};

use chrono::{DateTime, Utc};
use http::Method;
use serde::{Deserialize, Serialize};

use crate::checks::RollupState;
use crate::client::{FromBody, Query, decode};
use crate::error::{self, ApiError, ErrorBody};
use crate::repos::{RepoRef, WireRepoName};
use crate::users::UserSummary;
use crate::{Client, Fetched};

/// A pull request as lists and the title-bar indicator show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullSummary {
    /// The number (`#123`).
    pub number: u64,
    /// The title.
    pub title: String,
    /// Open, closed or merged.
    pub state: PullState,
    /// Whether it is a draft.
    pub draft: bool,
    /// The pull request's page on the web.
    pub url: String,
    /// The author's login; `None` when the account was deleted.
    pub author: Option<String>,
    /// The branch it merges into.
    pub base: String,
    /// The branch it comes from.
    pub head: PullHead,
    /// Last activity.
    pub updated_at: DateTime<Utc>,
    /// Whether maintainers may push to the head branch. `None` where the endpoint does not
    /// say (the REST list endpoint).
    pub maintainer_can_modify: Option<bool>,
    /// The review decision under branch protection. Only the pull request's own GraphQL
    /// queries report it; `None` from REST endpoints, from the open pull request listing
    /// ([`Client::open_pulls_page`], which leaves it out to stay light) and for repositories
    /// that require no reviews.
    pub review_decision: Option<ReviewDecision>,
    /// The CI rollup of the head commit. Only GraphQL reports it; `None` from REST endpoints
    /// and when the head commit has no checks.
    pub checks: Option<RollupState>,
}

/// Where a pull request comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullHead {
    /// The head branch name.
    pub branch: String,
    /// The head commit.
    pub sha: String,
    /// The repository holding the branch: the same repository or a fork. `None` when the fork
    /// was deleted; the commits stay reachable as `refs/pull/<number>/head`.
    pub repo: Option<RepoRef>,
}

/// The state of a pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullState {
    /// Open, including drafts.
    Open,
    /// Closed without merging.
    Closed,
    /// Merged.
    Merged,
}

/// A pull request's review decision under branch protection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[non_exhaustive]
pub enum ReviewDecision {
    /// Approved by the required reviewers.
    Approved,
    /// A reviewer asked for changes.
    ChangesRequested,
    /// Still needs an approving review.
    ReviewRequired,
    /// A decision this client does not know yet.
    #[serde(other)]
    Unknown,
}

/// A pull request template on the repository's default branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullTemplate {
    /// The file name (`pull_request_template.md`, `bug_fix.md`).
    pub filename: String,
    /// The Markdown body.
    pub body: String,
}

/// A pull request to create (`POST /repos/{owner}/{repo}/pulls`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NewPull {
    /// The title.
    pub title: String,
    /// The head branch: `branch` in the same repository, `owner:branch` from a fork.
    pub head: String,
    /// The branch to merge into.
    pub base: String,
    /// The description (Markdown).
    pub body: String,
    /// Open as a draft.
    pub draft: bool,
    /// Let maintainers of the base repository push to the head branch.
    pub maintainer_can_modify: bool,
}

/// A team that can be asked to review (`GET /repos/{owner}/{repo}/teams`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct TeamSummary {
    /// The slug the review request takes (`core`).
    pub slug: String,
    /// The display name (`Core`).
    pub name: String,
}

const PULLS_ROUTE: &str = "GET /repos/{owner}/{repo}/pulls";
const TEAMS_ROUTE: &str = "GET /repos/{owner}/{repo}/teams";
const CREATE_ROUTE: &str = "POST /repos/{owner}/{repo}/pulls";
const REVIEWERS_ROUTE: &str = "POST /repos/{owner}/{repo}/pulls/{number}/requested_reviewers";

const OPEN_PULLS: Query = Query {
    name: "OpenPulls",
    route: "POST /graphql OpenPulls",
    text: include_str!("graphql/open_pulls.graphql"),
};
const PULL_TEMPLATES: Query = Query {
    name: "PullTemplates",
    route: "POST /graphql PullTemplates",
    text: include_str!("graphql/pull_templates.graphql"),
};
const ASSIGNABLE_USERS: Query = Query {
    name: "AssignableUsers",
    route: "POST /graphql AssignableUsers",
    text: include_str!("graphql/assignable_users.graphql"),
};

/// How many pull requests of one head branch [`Client::pulls_for_branch`] returns.
const PULLS_PER_BRANCH: &str = "10";

/// How many pull requests the first page of [`Client::open_pulls_page`] asks for: few, so
/// GitHub answers quickly and the switcher has something to show at once.
const OPEN_PULLS_FIRST_PAGE: u32 = 25;

/// How many pull requests each later page asks for. A page of 100 with every head's CI
/// rollup took 7 to 10 s on a repository with thousands of open pull requests (measured
/// 2026-12-06), which is GitHub's time limit: it answered 502. A page of 50 takes about 2.5 s.
const OPEN_PULLS_PAGE: u32 = 50;

/// A pull request in a REST response (list item or the created pull request).
#[derive(Deserialize)]
struct WirePull {
    number: u64,
    title: String,
    state: String,
    #[serde(default)]
    draft: bool,
    html_url: String,
    user: Option<WireLogin>,
    base: WireBase,
    head: WireHead,
    updated_at: DateTime<Utc>,
    merged_at: Option<DateTime<Utc>>,
    maintainer_can_modify: Option<bool>,
}

#[derive(Deserialize)]
struct WireLogin {
    login: String,
}

#[derive(Deserialize)]
struct WireBase {
    #[serde(rename = "ref")]
    branch: String,
}

#[derive(Deserialize)]
struct WireHead {
    #[serde(rename = "ref")]
    branch: String,
    sha: String,
    repo: Option<WireRepoName>,
}

impl From<WirePull> for PullSummary {
    fn from(wire: WirePull) -> PullSummary {
        let state = if wire.state == "open" {
            PullState::Open
        } else if wire.merged_at.is_some() {
            PullState::Merged
        } else {
            PullState::Closed
        };
        PullSummary {
            number: wire.number,
            title: wire.title,
            state,
            draft: wire.draft,
            url: wire.html_url,
            author: wire.user.map(|user| user.login),
            base: wire.base.branch,
            head: PullHead {
                branch: wire.head.branch,
                sha: wire.head.sha,
                repo: wire.head.repo.map(RepoRef::from),
            },
            updated_at: wire.updated_at,
            maintainer_can_modify: wire.maintainer_can_modify,
            review_decision: None,
            checks: None,
        }
    }
}

impl FromBody for Vec<PullSummary> {
    fn from_body(body: &[u8]) -> Result<Vec<PullSummary>, ApiError> {
        let wire: Vec<WirePull> = decode(PULLS_ROUTE, body)?;
        Ok(wire.into_iter().map(PullSummary::from).collect())
    }
}

/// A repository's open pull requests with their CI rollup, as a cache holds them: the pages
/// of [`Client::open_pulls_page`] a caller read, joined by [`OpenPulls::cache_body`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpenPulls {
    /// Most recently updated first.
    pub pulls: Vec<PullSummary>,
    /// More are open than were read (the caller stopped before GitHub's last page): a branch
    /// without one in `pulls` may still have one, so "no pull request" cannot be said for it.
    pub truncated: bool,
}

impl OpenPulls {
    /// The body [`OpenPulls::from_body`](FromBody::from_body) decodes: each page's
    /// [`OpenPullsPage::raw`], first page first.
    pub fn cache_body(pages: &[serde_json::Value]) -> Result<Vec<u8>, ApiError> {
        serde_json::to_vec(pages).map_err(|source| ApiError::Decode {
            route: OPEN_PULLS.route,
            source,
        })
    }
}

/// One page of a repository's open pull requests ([`Client::open_pulls_page`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenPullsPage {
    /// Most recently updated first.
    pub pulls: Vec<PullSummary>,
    /// The cursor of the next page; `None` on GitHub's last page.
    pub next: Option<String>,
    /// The page's raw `data` object, for [`OpenPulls::cache_body`].
    pub raw: serde_json::Value,
}

impl FromBody for OpenPulls {
    /// Decodes the cached body: a JSON array of each page's `data` object. Bodies cached by
    /// earlier versions decode too: their pages were larger and also carried each pull
    /// request's state and review decision, which are ignored.
    fn from_body(body: &[u8]) -> Result<OpenPulls, ApiError> {
        let pages: Vec<OpenPullsData> = decode(OPEN_PULLS.route, body)?;
        // The pages are everything the caller read: a next page after the last one was not.
        // As in `open_pulls_page`, a next page counts only with a cursor to ask for it,
        // so the cached answer and the live one agree.
        let truncated = pages.last().is_some_and(|page| {
            page.repository.as_ref().is_some_and(|repository| {
                let info = &repository.pull_requests.page_info;
                info.has_next_page && info.end_cursor.is_some()
            })
        });
        // A pull request updated between two pages is on both (they are ordered by last
        // update); the first listing wins.
        let mut seen = std::collections::HashSet::new();
        let pulls = pages
            .into_iter()
            .filter_map(|page| page.repository)
            .flat_map(|repository| repository.pull_requests.nodes)
            .flatten()
            .map(PullSummary::from)
            .filter(|pull| seen.insert(pull.number))
            .collect();
        Ok(OpenPulls { pulls, truncated })
    }
}

#[derive(Deserialize)]
struct OpenPullsData {
    repository: Option<OpenPullsRepository>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenPullsRepository {
    pull_requests: GraphPullRequests,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphPullRequests {
    page_info: GraphPageInfo,
    nodes: Vec<Option<GraphPull>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphPageInfo {
    end_cursor: Option<String>,
    has_next_page: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphPull {
    number: u64,
    title: String,
    is_draft: bool,
    url: String,
    updated_at: DateTime<Utc>,
    maintainer_can_modify: bool,
    author: Option<WireLogin>,
    base_ref_name: String,
    head_ref_name: String,
    head_ref_oid: String,
    head_repository: Option<WireRepoName>,
    commits: GraphNodes<GraphCommitNode>,
}

/// A GraphQL connection's `nodes`; GraphQL allows null entries, which are skipped.
#[derive(Deserialize)]
struct GraphNodes<T> {
    nodes: Vec<Option<T>>,
}

#[derive(Deserialize)]
struct GraphCommitNode {
    commit: GraphCommit,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphCommit {
    status_check_rollup: Option<GraphRollup>,
}

#[derive(Deserialize)]
struct GraphRollup {
    state: GraphStatusState,
}

/// GraphQL's `StatusState`, the combined state of a commit's checks and statuses.
#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum GraphStatusState {
    Expected,
    Pending,
    Success,
    Failure,
    Error,
    #[serde(other)]
    Unknown,
}

impl GraphStatusState {
    fn rollup(self) -> Option<RollupState> {
        match self {
            GraphStatusState::Expected | GraphStatusState::Pending => Some(RollupState::Pending),
            GraphStatusState::Success => Some(RollupState::Success),
            GraphStatusState::Failure | GraphStatusState::Error => Some(RollupState::Failure),
            GraphStatusState::Unknown => None,
        }
    }
}

impl From<GraphPull> for PullSummary {
    /// A node of the open pull request listing: open, because the query lists only those.
    fn from(node: GraphPull) -> PullSummary {
        let checks = node
            .commits
            .nodes
            .into_iter()
            .flatten()
            .next()
            .and_then(|head| head.commit.status_check_rollup)
            .and_then(|rollup| rollup.state.rollup());
        PullSummary {
            number: node.number,
            title: node.title,
            state: PullState::Open,
            draft: node.is_draft,
            url: node.url,
            author: node.author.map(|author| author.login),
            base: node.base_ref_name,
            head: PullHead {
                branch: node.head_ref_name,
                sha: node.head_ref_oid,
                repo: node.head_repository.map(RepoRef::from),
            },
            updated_at: node.updated_at,
            maintainer_can_modify: Some(node.maintainer_can_modify),
            review_decision: None,
            checks,
        }
    }
}

#[derive(Deserialize)]
struct TemplatesData {
    repository: Option<TemplatesRepository>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TemplatesRepository {
    pull_request_templates: Option<Vec<GraphTemplate>>,
}

#[derive(Deserialize)]
struct GraphTemplate {
    filename: Option<String>,
    body: Option<String>,
}

#[derive(Deserialize)]
struct AssignableData {
    repository: Option<AssignableRepository>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AssignableRepository {
    assignable_users: GraphNodes<GraphUser>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphUser {
    login: String,
    database_id: Option<u64>,
    name: Option<String>,
    avatar_url: String,
}

/// `head` qualified with an owner, as the `head` filter of the pulls endpoint wants it.
fn qualified_head(repo: &RepoRef, head: &str) -> String {
    if head.contains(':') {
        head.to_owned()
    } else {
        format!("{}:{head}", repo.owner)
    }
}

/// Picks the template GitHub would prefill (rules on [`Client::pull_template`]).
fn choose_template(templates: Vec<GraphTemplate>) -> Option<String> {
    let mut with_body: Vec<GraphTemplate> = templates
        .into_iter()
        .filter(|template| {
            template
                .body
                .as_deref()
                .is_some_and(|body| !body.trim().is_empty())
        })
        .collect();
    let default = with_body.iter().position(|template| {
        template
            .filename
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case("pull_request_template.md"))
    });
    match default {
        Some(index) => with_body.swap_remove(index).body,
        None if with_body.len() == 1 => with_body.pop().and_then(|template| template.body),
        None => None,
    }
}

impl Client {
    /// The most recently updated pull requests (any state, up to 10) whose head is `head`,
    /// revalidated with `etag`. `head` is `branch` in `repo` or `owner:branch` in a fork. The
    /// title-bar indicator shows the open one, or the latest merged or closed one.
    #[tracing::instrument(skip_all)]
    pub async fn pulls_for_branch(
        &self,
        repo: &RepoRef,
        head: &str,
        etag: Option<&str>,
    ) -> Result<Fetched<Vec<PullSummary>>, ApiError> {
        let mut url = self.rest_url(&["repos", &repo.owner, &repo.name, "pulls"]);
        url.query_pairs_mut()
            .append_pair("head", &qualified_head(repo, head))
            .append_pair("state", "all")
            .append_pair("sort", "updated")
            .append_pair("direction", "desc")
            .append_pair("per_page", PULLS_PER_BRANCH);
        self.get_fetched(url, PULLS_ROUTE, etag).await
    }

    /// One page of the repository's open pull requests, most recently updated first, each with
    /// its head's CI rollup: the first 25 without `after`, then 50 after a page's
    /// [`OpenPullsPage::next`]. Small pages keep the query light enough for GitHub to answer
    /// on a repository with thousands of open pull requests; the caller decides how many
    /// pages to read and shows each as it comes (the branch switcher). GraphQL has no ETags,
    /// so callers refresh the listing sparingly and cache it with [`OpenPulls::cache_body`].
    #[tracing::instrument(skip_all)]
    pub async fn open_pulls_page(
        &self,
        repo: &RepoRef,
        after: Option<&str>,
    ) -> Result<OpenPullsPage, ApiError> {
        let first = if after.is_some() {
            OPEN_PULLS_PAGE
        } else {
            OPEN_PULLS_FIRST_PAGE
        };
        let variables = serde_json::json!({
            "owner": repo.owner,
            "name": repo.name,
            "first": first,
            "after": after,
        });
        let raw: serde_json::Value = self.graphql_query(&OPEN_PULLS, variables).await?;
        let data: OpenPullsData =
            serde_json::from_value(raw.clone()).map_err(|source| ApiError::Decode {
                route: OPEN_PULLS.route,
                source,
            })?;
        let page = data.repository.ok_or(ApiError::NotFound)?.pull_requests;
        let next = page
            .page_info
            .end_cursor
            .filter(|_| page.page_info.has_next_page);
        let pulls = page
            .nodes
            .into_iter()
            .flatten()
            .map(PullSummary::from)
            .collect();
        Ok(OpenPullsPage { pulls, next, raw })
    }

    /// Opens a pull request. A 422 because one is already open for the head becomes
    /// [`ApiError::AlreadyExists`] with that pull request's URL (looked up with one more
    /// request); other refusals are [`ApiError::Validation`] with GitHub's messages.
    /// Never retried: a retry could open a second pull request.
    #[tracing::instrument(skip_all)]
    pub async fn create_pull(
        &self,
        repo: &RepoRef,
        new: &NewPull,
    ) -> Result<PullSummary, ApiError> {
        let url = self.rest_url(&["repos", &repo.owner, &repo.name, "pulls"]);
        let payload = serde_json::to_vec(new).map_err(|source| ApiError::Decode {
            route: CREATE_ROUTE,
            source,
        })?;
        let request = self
            .request(Method::POST, url, CREATE_ROUTE)?
            .body("application/json", payload);
        let response = self.send(request).await?;
        if response.status.is_success() {
            let wire: WirePull = decode(CREATE_ROUTE, &response.body)?;
            return Ok(PullSummary::from(wire));
        }
        let failure = error::from_response(&response);
        let already_exists = matches!(&failure, ApiError::Validation { .. })
            && ErrorBody::parse(&response.body)
                .messages()
                .iter()
                .any(|message| {
                    message
                        .to_ascii_lowercase()
                        .contains("pull request already exists")
                });
        if !already_exists {
            return Err(failure);
        }
        let existing = self.pulls_for_branch(repo, &new.head, None).await;
        let url = match existing {
            Ok(Fetched::Fresh { value, .. }) => value
                .into_iter()
                .find(|pull| pull.state == PullState::Open)
                .map(|pull| pull.url),
            Ok(Fetched::NotModified) | Err(_) => None,
        };
        Err(ApiError::AlreadyExists { url })
    }

    /// Asks `logins` to review pull request `number`. Does nothing for an empty list. GitHub
    /// answers 422 when a login cannot review (not a collaborator, or the author).
    #[tracing::instrument(skip_all)]
    pub async fn request_reviewers(
        &self,
        repo: &RepoRef,
        number: u64,
        logins: &[String],
    ) -> Result<(), ApiError> {
        if logins.is_empty() {
            return Ok(());
        }
        let number = number.to_string();
        let url = self.rest_url(&[
            "repos",
            &repo.owner,
            &repo.name,
            "pulls",
            &number,
            "requested_reviewers",
        ]);
        let payload = serde_json::json!({ "reviewers": logins }).to_string();
        let request = self
            .request(Method::POST, url, REVIEWERS_ROUTE)?
            .body("application/json", payload);
        self.send_ok(request).await.map(drop)
    }

    /// The body template GitHub would prefill from the default branch: the conventional
    /// `pull_request_template.md` (root, `docs/` or `.github/`, any case) when it exists,
    /// otherwise the only template. Several templates in a `PULL_REQUEST_TEMPLATE/` directory
    /// and no default give `None`, as do empty templates.
    #[tracing::instrument(skip_all)]
    pub async fn pull_template(&self, repo: &RepoRef) -> Result<Option<String>, ApiError> {
        let variables = serde_json::json!({ "owner": repo.owner, "name": repo.name });
        let data: TemplatesData = self.graphql_query(&PULL_TEMPLATES, variables).await?;
        let templates = data.repository.ok_or(ApiError::NotFound)?;
        Ok(choose_template(
            templates.pull_request_templates.unwrap_or_default(),
        ))
    }

    /// Every non-empty pull request template on the default branch, in GitHub's order, for a
    /// picker when the repository has several (a `PULL_REQUEST_TEMPLATE/` directory).
    #[tracing::instrument(skip_all)]
    pub async fn pull_templates(&self, repo: &RepoRef) -> Result<Vec<PullTemplate>, ApiError> {
        let variables = serde_json::json!({ "owner": repo.owner, "name": repo.name });
        let data: TemplatesData = self.graphql_query(&PULL_TEMPLATES, variables).await?;
        let templates = data.repository.ok_or(ApiError::NotFound)?;
        Ok(templates
            .pull_request_templates
            .unwrap_or_default()
            .into_iter()
            .filter_map(|template| {
                let body = template.body.filter(|body| !body.trim().is_empty())?;
                Some(PullTemplate {
                    filename: template.filename.unwrap_or_default(),
                    body,
                })
            })
            .collect())
    }

    /// The first 100 teams with access to the repository, which can be asked to review
    /// (docs.github.com/en/rest/repos/repos "List repository teams", API 2026-03-10). A
    /// repository owned by a person has no teams; GitHub answers that with 404, read here as
    /// none.
    #[tracing::instrument(skip_all)]
    pub async fn reviewer_teams(&self, repo: &RepoRef) -> Result<Vec<TeamSummary>, ApiError> {
        let mut url = self.rest_url(&["repos", &repo.owner, &repo.name, "teams"]);
        url.query_pairs_mut().append_pair("per_page", "100");
        match self.get_json::<Vec<TeamSummary>>(url, TEAMS_ROUTE).await {
            Ok((teams, _)) => Ok(teams),
            Err(ApiError::NotFound) => Ok(Vec::new()),
            Err(error) => Err(error),
        }
    }

    /// Up to 20 users who can be requested as reviewers and whose login or name matches
    /// `query` (the repository's assignable users, as the GitHub CLI uses for its picker). An
    /// empty query lists the first 20.
    #[tracing::instrument(skip_all)]
    pub async fn collaborators(
        &self,
        repo: &RepoRef,
        query: &str,
    ) -> Result<Vec<UserSummary>, ApiError> {
        let variables = serde_json::json!({
            "owner": repo.owner,
            "name": repo.name,
            "search": query,
        });
        let data: AssignableData = self.graphql_query(&ASSIGNABLE_USERS, variables).await?;
        let users = data.repository.ok_or(ApiError::NotFound)?.assignable_users;
        Ok(users
            .nodes
            .into_iter()
            .flatten()
            .map(|user| UserSummary {
                login: user.login,
                id: user.database_id,
                name: user.name.filter(|name| !name.is_empty()),
                avatar_url: user.avatar_url,
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn template(filename: &str, body: &str) -> GraphTemplate {
        GraphTemplate {
            filename: Some(filename.to_owned()),
            body: Some(body.to_owned()),
        }
    }

    #[test]
    fn the_default_template_wins() {
        let chosen = choose_template(vec![
            template("bug.md", "bug"),
            template("PULL_REQUEST_TEMPLATE.md", "default"),
            template("feature.md", "feature"),
        ]);
        assert_eq!(chosen.as_deref(), Some("default"));
    }

    #[test]
    fn a_single_template_is_used_whatever_its_name() {
        assert_eq!(
            choose_template(vec![template("feature.md", "feature")]).as_deref(),
            Some("feature")
        );
    }

    #[test]
    fn several_named_templates_or_empty_ones_give_none() {
        assert_eq!(
            choose_template(vec![template("bug.md", "bug"), template("feature.md", "f")]),
            None
        );
        assert_eq!(
            choose_template(vec![template("pull_request_template.md", " \n")]),
            None
        );
        assert_eq!(choose_template(Vec::new()), None);
    }

    /// A body cached before the listing went light: pages of 100 whose nodes also say their
    /// state and review decision. It still decodes, so the switcher shows it while the first
    /// lighter page loads.
    #[test]
    fn a_body_cached_by_an_earlier_version_still_decodes() {
        let node = |number: u64| {
            serde_json::json!({
                "number": number,
                "title": "t",
                "state": "OPEN",
                "isDraft": false,
                "url": format!("https://github.com/o/r/pull/{number}"),
                "updatedAt": "2026-12-01T10:00:00Z",
                "maintainerCanModify": false,
                "author": null,
                "baseRefName": "main",
                "headRefName": "topic",
                "headRefOid": "711d6c84479fdb74cf51ca6b59265bbd16763ef8",
                "headRepository": null,
                "reviewDecision": "CHANGES_REQUESTED",
                "commits": { "nodes": [
                    { "commit": { "statusCheckRollup": { "state": "FAILURE" } } }
                ] }
            })
        };
        let page = |numbers: &[u64], more: bool| {
            let nodes: Vec<serde_json::Value> = numbers.iter().copied().map(node).collect();
            serde_json::json!({ "repository": { "pullRequests": {
                "pageInfo": { "endCursor": "c", "hasNextPage": more },
                "nodes": nodes
            } } })
        };
        let decode =
            |pages: serde_json::Value| OpenPulls::from_body(pages.to_string().as_bytes()).unwrap();

        let whole = decode(serde_json::json!([page(&[7, 6], true), page(&[5], false)]));
        let numbers: Vec<u64> = whole.pulls.iter().map(|pull| pull.number).collect();
        assert_eq!(numbers, [7, 6, 5]);
        assert!(!whole.truncated);
        let pull = &whole.pulls[0];
        assert_eq!(pull.state, PullState::Open);
        assert_eq!(pull.checks, Some(RollupState::Failure));
        assert_eq!(pull.review_decision, None, "no longer part of the listing");

        // The old cap was five pages; whatever the cap, a next page after the last one read
        // means the list is cut short.
        assert!(decode(serde_json::json!([page(&[7], true)])).truncated);
        assert!(!decode(serde_json::json!([])).truncated);
    }

    #[test]
    fn heads_are_qualified_with_the_repository_owner() {
        let repo = RepoRef::new("cli", "go-gh");
        assert_eq!(qualified_head(&repo, "topic"), "cli:topic");
        assert_eq!(
            qualified_head(&repo, "fork-owner:topic"),
            "fork-owner:topic"
        );
    }
}
