//! Pull request lists: the row model [`PullRow`], a repository's pull requests
//! a page at a time ([`Client::pull_list`]), and the cheap REST probe that says whether the
//! list changed at all ([`Client::pull_list_probe`]). Searches return the same rows
//! (`search.rs`).
//!
//! # Caching
//!
//! GraphQL has no ETags, so the list is refetched only when the probe — the most recently
//! updated pull request of any state, asked with `If-None-Match` — comes back changed; an
//! authenticated 304 costs no primary rate limit. Each row keeps the
//! raw JSON of its GraphQL node: callers cache that, and [`PullRow::from_body`] rebuilds the
//! row on the next start, so the row model can change without a cache migration.
//!
//! # Wire format
//!
//! Both queries select the fragment `PullRowFields` (the same text heads both `.graphql`
//! files; a test keeps them identical). Enum values GitHub may extend decode with a fallback,
//! never an error.

use bytes::Bytes;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::checks::{CheckCounts, RollupState};
use crate::client::{FromBody, decode};
use crate::diffstat::DiffStat;
use crate::graphql::{GraphQlOperation, OperationKind};
use crate::labels::Label;
use crate::older_servers::DocumentKind;
use crate::pulls::{PullHead, PullState, PullSummary, ReviewDecision};
use crate::repos::RepoRef;
use crate::stacks::{RowStack, WireRowStack};
use crate::timeline::Actor;
use crate::{ApiError, Client, Fetched};

/// The route the probe is logged under.
const PROBE_ROUTE: &str = "GET /repos/{owner}/{repo}/pulls";

/// One pull request as list rows show it: enough for its row (state, title, number,
/// author, labels, checks, review state, reviewers, comments, age, diffstat) without the
/// detail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRow {
    /// GraphQL node id.
    pub id: String,
    /// The repository it belongs to (rows of a search span repositories).
    pub repo: RepoRef,
    /// The number (`#418`).
    pub number: u64,
    /// The title.
    pub title: String,
    /// Open, closed or merged.
    pub state: PullState,
    /// Whether it is a draft.
    pub draft: bool,
    /// Its page on the web.
    pub url: String,
    /// The author; `None` when the account was deleted.
    pub author: Option<Actor>,
    /// The branch it merges into.
    pub base: String,
    /// The branch it comes from.
    pub head: String,
    /// The head commit.
    pub head_sha: String,
    /// The repository holding the head branch: this one or a fork. `None` when the fork was
    /// deleted (the commits stay reachable as `refs/pull/<number>/head`).
    pub head_repo: Option<RepoRef>,
    /// Whether maintainers may push to the head branch.
    pub maintainer_can_modify: bool,
    /// When it was opened.
    pub created_at: DateTime<Utc>,
    /// Last activity, the list's sort key and the unread marker's reference.
    pub updated_at: DateTime<Utc>,
    /// The review decision under branch protection; `None` when the base branch requires no
    /// reviews.
    pub review_decision: Option<ReviewDecision>,
    /// Comments of every kind (conversation and review comments).
    pub comments: u64,
    /// The first labels by name.
    pub labels: Vec<Label>,
    /// How many labels the pull request has in all (`labels` holds at most ten).
    pub label_count: u64,
    /// The latest opinion of each reviewer, then those still asked to review.
    pub reviewers: Vec<RowReviewer>,
    /// The head commit's checks; `None` when it has none.
    pub checks: Option<ChecksSummary>,
    /// Lines added and removed and files changed; `None` for a row cached before rows
    /// carried it.
    pub diffstat: Option<DiffStat>,
    /// Its place in a stack; `None` for one that is in none.
    pub stack: Option<RowStack>,
}

impl PullRow {
    /// The row as the pull request paths take it (checking out).
    pub fn summary(&self) -> PullSummary {
        PullSummary {
            number: self.number,
            title: self.title.clone(),
            state: self.state,
            draft: self.draft,
            url: self.url.clone(),
            author: self.author.as_ref().map(|author| author.login.clone()),
            base: self.base.clone(),
            head: PullHead {
                branch: self.head.clone(),
                sha: self.head_sha.clone(),
                repo: self.head_repo.clone(),
            },
            updated_at: self.updated_at,
            maintainer_can_modify: Some(self.maintainer_can_modify),
            review_decision: self.review_decision,
            checks: self.checks.map(|checks| checks.state),
        }
    }
}

/// Someone asked to review a pull request, or who did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowReviewer {
    /// The user's login, or a team's slug.
    pub login: String,
    /// The user's avatar, 64 px; `None` for teams.
    pub avatar_url: Option<String>,
    /// Where their review stands.
    pub review: RowReview,
}

/// Where one reviewer's review stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowReview {
    /// Asked to review (or asked again) and not yet done.
    Requested,
    /// Approved.
    Approved,
    /// Asked for changes.
    ChangesRequested,
    /// Commented without approving, or a review that was dismissed.
    Commented,
}

/// The head commit's checks in counts, for "4/4" and "1 failing".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChecksSummary {
    /// GitHub's combined state.
    pub state: RollupState,
    /// How many checks and statuses are in each bucket.
    pub counts: CheckCounts,
}

impl ChecksSummary {
    /// Every check and status counted.
    pub fn total(&self) -> usize {
        let CheckCounts {
            pending,
            success,
            failure,
            neutral,
        } = self.counts;
        pending + success + failure + neutral
    }
}

/// Which of a repository's pull requests [`Client::pull_list`] lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PullListState {
    /// Open, drafts included.
    Open,
    /// Closed or merged.
    Closed,
}

impl PullListState {
    /// The `states` argument of `repository.pullRequests`.
    fn states(self) -> &'static [&'static str] {
        match self {
            PullListState::Open => &["OPEN"],
            PullListState::Closed => &["CLOSED", "MERGED"],
        }
    }
}

/// One page of rows, with the cursor of the next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullPage {
    /// The rows, each with the raw JSON of its node for the cache.
    pub rows: Vec<CachedRow>,
    /// How many rows match in all (for "50 of 214").
    pub total: u64,
    /// The cursor to ask for the next page with; `None` on the last page.
    pub next: Option<String>,
}

/// A row and the node JSON it was decoded from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedRow {
    /// The decoded row.
    pub row: PullRow,
    /// The node's JSON, for [`PullRow::from_body`].
    pub body: Bytes,
}

/// What [`Client::pull_list_probe`] saw: the most recently updated pull request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PullProbe {
    /// Its number and update time; `None` when the repository has no pull requests.
    pub latest: Option<(u64, DateTime<Utc>)>,
}

impl FromBody for PullProbe {
    fn from_body(body: &[u8]) -> Result<PullProbe, ApiError> {
        let pulls: Vec<ProbePull> = decode(PROBE_ROUTE, body)?;
        Ok(PullProbe {
            latest: pulls.first().map(|pull| (pull.number, pull.updated_at)),
        })
    }
}

#[derive(Deserialize)]
struct ProbePull {
    number: u64,
    updated_at: DateTime<Utc>,
}

impl FromBody for PullRow {
    /// Decodes a cached node (a [`CachedRow::body`]).
    fn from_body(body: &[u8]) -> Result<PullRow, ApiError> {
        let node: WireRow = decode(PullList::NAME, body)?;
        Ok(node.into())
    }
}

/// `PullRequestList` (`graphql/pull_list.graphql`).
pub(crate) struct PullList;

#[derive(Serialize)]
pub(crate) struct PullListVariables {
    owner: String,
    name: String,
    states: &'static [&'static str],
    after: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct PullListData {
    repository: Option<PullListRepository>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PullListRepository {
    pull_requests: Connection,
}

impl GraphQlOperation for PullList {
    const NAME: &'static str = "PullRequestList";
    const DOCUMENT: &'static str = include_str!("graphql/pull_list.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = PullListVariables;
    type Data = PullListData;
}

/// `PullRequestListBasic` (`graphql/pull_list_basic.graphql`): [`PullList`] for a server
/// whose schema refuses it.
pub(crate) struct PullListBasic;

impl GraphQlOperation for PullListBasic {
    const NAME: &'static str = "PullRequestListBasic";
    const DOCUMENT: &'static str = include_str!("graphql/pull_list_basic.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = PullListVariables;
    type Data = PullListData;
}

/// A connection of row nodes: `pullRequests` or `search`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Connection {
    #[serde(alias = "issueCount")]
    total_count: u64,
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

impl Connection {
    /// The page's rows: pull request nodes decoded, anything else (an issue in a search
    /// without `is:pr`, a null node) skipped.
    pub(crate) fn into_page(self, route: &'static str) -> Result<PullPage, ApiError> {
        let mut rows = Vec::with_capacity(self.nodes.len());
        for node in self.nodes.into_iter().flatten() {
            let typename = node.get("__typename").and_then(serde_json::Value::as_str);
            if typename.is_some_and(|name| name != "PullRequest") {
                continue;
            }
            let body =
                serde_json::to_vec(&node).map_err(|source| ApiError::Decode { route, source })?;
            let wire: WireRow = serde_json::from_value(node)
                .map_err(|source| ApiError::Decode { route, source })?;
            rows.push(CachedRow {
                row: wire.into(),
                body: body.into(),
            });
        }
        let next = match self.page_info.end_cursor {
            Some(cursor) if self.page_info.has_next_page => Some(cursor),
            _ => None,
        };
        Ok(PullPage {
            rows,
            total: self.total_count,
            next,
        })
    }
}

impl Client {
    /// One page of `repo`'s pull requests in `state`, most recently updated first, starting
    /// after `cursor` (the previous page's [`PullPage::next`]). One GraphQL call, cost 1–2.
    #[tracing::instrument(skip_all)]
    pub async fn pull_list(
        &self,
        repo: &RepoRef,
        state: PullListState,
        cursor: Option<&str>,
    ) -> Result<PullPage, ApiError> {
        let variables = PullListVariables {
            owner: repo.owner.clone(),
            name: repo.name.clone(),
            states: state.states(),
            after: cursor.map(str::to_owned),
        };
        let (data, _) = self
            .graphql_or_basic::<PullList, PullListBasic>(DocumentKind::PullRows, &variables)
            .await?;
        data.repository
            .ok_or(ApiError::NotFound)?
            .pull_requests
            .into_page(PullList::NAME)
    }

    /// The most recently updated pull request of `repo` in any state, revalidated with `etag`
    /// (`GET /repos/{owner}/{repo}/pulls?state=all&sort=updated&direction=desc&per_page=1`).
    /// Any change to any pull request moves it, so a 304 means the cached lists are current;
    /// a 304 costs no primary rate limit.
    #[tracing::instrument(skip_all)]
    pub async fn pull_list_probe(
        &self,
        repo: &RepoRef,
        etag: Option<&str>,
    ) -> Result<Fetched<PullProbe>, ApiError> {
        let mut url = self.rest_url(&["repos", &repo.owner, &repo.name, "pulls"]);
        url.query_pairs_mut()
            .append_pair("state", "all")
            .append_pair("sort", "updated")
            .append_pair("direction", "desc")
            .append_pair("per_page", "1");
        self.get_fetched(url, PROBE_ROUTE, etag).await
    }
}

/// A `PullRowFields` node.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireRow {
    id: String,
    number: u64,
    title: String,
    state: WirePullState,
    is_draft: bool,
    url: String,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    author: Option<Actor>,
    repository: WireRepository,
    base_ref_name: String,
    head_ref_name: String,
    head_ref_oid: String,
    head_repository: Option<WireRepository>,
    maintainer_can_modify: bool,
    review_decision: Option<ReviewDecision>,
    total_comments_count: Option<u64>,
    // Optional so a node cached before the fragment asked for them still decodes.
    additions: Option<u64>,
    deletions: Option<u64>,
    changed_files: Option<u64>,
    /// Absent from the basic documents and from rows cached before it was read.
    stack_entry: Option<WireRowStack>,
    labels: Option<WireLabels>,
    review_requests: Option<Nodes<WireReviewRequest>>,
    latest_opinionated_reviews: Option<Nodes<WireReview>>,
    commits: Nodes<WireCommitNode>,
}

#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum WirePullState {
    Open,
    Closed,
    Merged,
    #[serde(other)]
    Unknown,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireActor {
    login: String,
    avatar_url: Option<String>,
}

#[derive(Deserialize)]
struct WireRepository {
    name: String,
    owner: WireOwner,
}

#[derive(Deserialize)]
struct WireOwner {
    login: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireLabels {
    total_count: u64,
    nodes: Vec<Option<Label>>,
}

/// A GraphQL connection's `nodes`; null entries are skipped.
#[derive(Deserialize)]
struct Nodes<T> {
    nodes: Vec<Option<T>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireReviewRequest {
    requested_reviewer: Option<WireRequested>,
}

/// A requested reviewer: a user, a team, or a kind this client does not know (a bot, a
/// mannequin), which is skipped.
#[derive(Deserialize)]
#[serde(tag = "__typename")]
enum WireRequested {
    User(WireActor),
    Team {
        slug: String,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct WireReview {
    state: WireReviewState,
    author: Option<WireActor>,
}

#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum WireReviewState {
    Approved,
    ChangesRequested,
    Commented,
    Dismissed,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct WireCommitNode {
    commit: WireCommit,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireCommit {
    status_check_rollup: Option<WireRollup>,
}

#[derive(Deserialize)]
struct WireRollup {
    state: String,
    contexts: WireContexts,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireContexts {
    check_run_counts_by_state: Option<Vec<WireCount>>,
    status_context_counts_by_state: Option<Vec<WireCount>>,
}

#[derive(Deserialize)]
struct WireCount {
    state: String,
    count: usize,
}

/// The bucket a check run in `state` (GraphQL `CheckRunState`) counts in, by the rules the
/// checks popover uses for REST conclusions: cancelled and timed-out runs fail, skipped and
/// neutral ones pass quietly, anything unfinished is pending.
fn check_run_bucket<'a>(state: &str, counts: &'a mut CheckCounts) -> &'a mut usize {
    match state {
        "SUCCESS" => &mut counts.success,
        "FAILURE" | "TIMED_OUT" | "STARTUP_FAILURE" | "ACTION_REQUIRED" | "CANCELLED" => {
            &mut counts.failure
        }
        "QUEUED" | "IN_PROGRESS" | "PENDING" | "WAITING" => &mut counts.pending,
        _ => &mut counts.neutral,
    }
}

/// The bucket a commit status in `state` (GraphQL `StatusState`) counts in.
fn status_bucket<'a>(state: &str, counts: &'a mut CheckCounts) -> &'a mut usize {
    match state {
        "SUCCESS" => &mut counts.success,
        "FAILURE" | "ERROR" => &mut counts.failure,
        "PENDING" | "EXPECTED" => &mut counts.pending,
        _ => &mut counts.neutral,
    }
}

impl WireRollup {
    fn summary(self) -> Option<ChecksSummary> {
        let state = match self.state.as_str() {
            "SUCCESS" => RollupState::Success,
            "FAILURE" | "ERROR" => RollupState::Failure,
            "PENDING" | "EXPECTED" => RollupState::Pending,
            _ => return None,
        };
        let mut counts = CheckCounts::default();
        for count in self.contexts.check_run_counts_by_state.unwrap_or_default() {
            *check_run_bucket(&count.state, &mut counts) += count.count;
        }
        for count in self
            .contexts
            .status_context_counts_by_state
            .unwrap_or_default()
        {
            *status_bucket(&count.state, &mut counts) += count.count;
        }
        Some(ChecksSummary { state, counts })
    }
}

/// The reviewers to show: each reviewer's latest opinion first, then everyone asked to
/// review. Someone asked again after reviewing reads as requested (their old opinion no
/// longer stands), and each login appears once.
fn reviewers(
    reviews: Option<Nodes<WireReview>>,
    requests: Option<Nodes<WireReviewRequest>>,
) -> Vec<RowReviewer> {
    let mut reviewers: Vec<RowReviewer> = Vec::new();
    for review in reviews.into_iter().flat_map(|nodes| nodes.nodes).flatten() {
        let Some(author) = review.author else {
            continue;
        };
        let state = match review.state {
            WireReviewState::Approved => RowReview::Approved,
            WireReviewState::ChangesRequested => RowReview::ChangesRequested,
            WireReviewState::Commented | WireReviewState::Dismissed => RowReview::Commented,
            WireReviewState::Other => continue,
        };
        reviewers.push(RowReviewer {
            login: author.login,
            avatar_url: author.avatar_url,
            review: state,
        });
    }
    let requested = requests
        .into_iter()
        .flat_map(|nodes| nodes.nodes)
        .flatten()
        .filter_map(|request| match request.requested_reviewer? {
            WireRequested::User(user) => Some((user.login, user.avatar_url)),
            WireRequested::Team { slug } => Some((slug, None)),
            WireRequested::Other => None,
        });
    for (login, avatar_url) in requested {
        match reviewers
            .iter_mut()
            .find(|reviewer| reviewer.login == login)
        {
            Some(existing) => existing.review = RowReview::Requested,
            None => reviewers.push(RowReviewer {
                login,
                avatar_url,
                review: RowReview::Requested,
            }),
        }
    }
    reviewers
}

impl From<WireRow> for PullRow {
    fn from(wire: WireRow) -> PullRow {
        let state = match wire.state {
            WirePullState::Open => PullState::Open,
            WirePullState::Merged => PullState::Merged,
            // An unknown state reads as closed, as everywhere else in this crate.
            WirePullState::Closed | WirePullState::Unknown => PullState::Closed,
        };
        let (labels, label_count) = match wire.labels {
            Some(labels) => (
                labels.nodes.into_iter().flatten().collect::<Vec<_>>(),
                labels.total_count,
            ),
            None => (Vec::new(), 0),
        };
        let checks = wire
            .commits
            .nodes
            .into_iter()
            .flatten()
            .next()
            .and_then(|node| node.commit.status_check_rollup)
            .and_then(WireRollup::summary);
        PullRow {
            id: wire.id,
            repo: RepoRef::new(wire.repository.owner.login, wire.repository.name),
            number: wire.number,
            title: wire.title,
            state,
            draft: wire.is_draft,
            url: wire.url,
            author: wire.author,
            base: wire.base_ref_name,
            head: wire.head_ref_name,
            head_sha: wire.head_ref_oid,
            head_repo: wire
                .head_repository
                .map(|repo| RepoRef::new(repo.owner.login, repo.name)),
            maintainer_can_modify: wire.maintainer_can_modify,
            created_at: wire.created_at,
            updated_at: wire.updated_at,
            review_decision: wire.review_decision,
            comments: wire.total_comments_count.unwrap_or(0),
            label_count: label_count.max(u64::try_from(labels.len()).unwrap_or(u64::MAX)),
            labels,
            reviewers: reviewers(wire.latest_opinionated_reviews, wire.review_requests),
            checks,
            diffstat: DiffStat::from_wire(wire.additions, wire.deletions, wire.changed_files),
            stack: wire.stack_entry.and_then(WireRowStack::place),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `PullRowFields` fragment of a document: from `fragment` to the first line that
    /// closes it.
    fn fragment(document: &str) -> &str {
        let start = document.find("fragment PullRowFields").unwrap();
        let end = document[start..].find("\n}\n").unwrap();
        &document[start..start + end]
    }

    /// A row cached before `PullRowFields` asked for line counts still decodes, without a
    /// diffstat; one with them carries it.
    #[test]
    fn a_row_decodes_its_diffstat_and_an_older_cached_row_has_none() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../tests/fixtures/pulls_list_open.json")).unwrap();
        let mut node = fixture["exchanges"][0]["response"]["body"]["data"]["repository"]
            ["pullRequests"]["nodes"][0]
            .clone();
        let older = PullRow::from_body(&serde_json::to_vec(&node).unwrap()).unwrap();
        assert_eq!(older.diffstat, None);

        node["additions"] = serde_json::json!(46);
        node["deletions"] = serde_json::json!(15);
        node["changedFiles"] = serde_json::json!(2);
        let row = PullRow::from_body(&serde_json::to_vec(&node).unwrap()).unwrap();
        assert_eq!(
            row.diffstat,
            Some(DiffStat {
                additions: 46,
                deletions: 15,
                changed_files: Some(2),
            })
        );
    }

    #[test]
    fn both_documents_share_one_row_fragment() {
        assert_eq!(
            fragment(PullList::DOCUMENT),
            fragment(include_str!("graphql/search_pulls.graphql"))
        );
    }

    fn rollup(state: &str, runs: &[(&str, usize)], statuses: &[(&str, usize)]) -> WireRollup {
        let counts = |pairs: &[(&str, usize)]| {
            Some(
                pairs
                    .iter()
                    .map(|&(state, count)| WireCount {
                        state: state.to_owned(),
                        count,
                    })
                    .collect(),
            )
        };
        WireRollup {
            state: state.to_owned(),
            contexts: WireContexts {
                check_run_counts_by_state: counts(runs),
                status_context_counts_by_state: counts(statuses),
            },
        }
    }

    #[test]
    fn check_counts_bucket_runs_and_statuses_together() {
        let summary = rollup(
            "FAILURE",
            &[
                ("SUCCESS", 3),
                ("CANCELLED", 1),
                ("TIMED_OUT", 1),
                ("SKIPPED", 2),
                ("IN_PROGRESS", 1),
                ("SOMETHING_NEW", 1),
            ],
            &[("ERROR", 1), ("EXPECTED", 1), ("SUCCESS", 1)],
        )
        .summary()
        .unwrap();
        assert_eq!(summary.state, RollupState::Failure);
        assert_eq!(
            summary.counts,
            CheckCounts {
                pending: 2,
                success: 4,
                failure: 3,
                neutral: 3,
            }
        );
        assert_eq!(summary.total(), 12);
    }

    #[test]
    fn an_unknown_rollup_state_means_no_summary() {
        assert_eq!(rollup("WHATEVER", &[("SUCCESS", 1)], &[]).summary(), None);
        assert_eq!(
            rollup("EXPECTED", &[], &[]).summary().map(|s| s.state),
            Some(RollupState::Pending)
        );
    }

    fn actor(login: &str) -> WireActor {
        WireActor {
            login: login.to_owned(),
            avatar_url: None,
        }
    }

    #[test]
    fn a_reviewer_asked_again_reads_as_requested_once() {
        let reviews = Nodes {
            nodes: vec![
                Some(WireReview {
                    state: WireReviewState::Approved,
                    author: Some(actor("mkovac")),
                }),
                Some(WireReview {
                    state: WireReviewState::ChangesRequested,
                    author: Some(actor("ines")),
                }),
                Some(WireReview {
                    state: WireReviewState::Dismissed,
                    author: Some(actor("tomas")),
                }),
                Some(WireReview {
                    state: WireReviewState::Other,
                    author: Some(actor("ghost")),
                }),
            ],
        };
        let requests = Nodes {
            nodes: vec![
                Some(WireReviewRequest {
                    requested_reviewer: Some(WireRequested::User(WireActor {
                        login: "ines".to_owned(),
                        avatar_url: None,
                    })),
                }),
                Some(WireReviewRequest {
                    requested_reviewer: Some(WireRequested::Team {
                        slug: "core".to_owned(),
                    }),
                }),
                Some(WireReviewRequest {
                    requested_reviewer: Some(WireRequested::Other),
                }),
                None,
            ],
        };
        let got: Vec<(String, RowReview)> = reviewers(Some(reviews), Some(requests))
            .into_iter()
            .map(|reviewer| (reviewer.login, reviewer.review))
            .collect();
        assert_eq!(
            got,
            [
                ("mkovac".to_owned(), RowReview::Approved),
                ("ines".to_owned(), RowReview::Requested),
                ("tomas".to_owned(), RowReview::Commented),
                ("core".to_owned(), RowReview::Requested),
            ]
        );
    }
}
