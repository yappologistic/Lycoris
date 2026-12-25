//! Issues: the repository list and search
//! ([`IssueSummary`] rows, with the issue type), the repository's pinned issues
//! ([`IssuePage::pinned`]), the detail with its conversation, sub-issues, dependencies, issue
//! fields and linked branches ([`IssueDetail`]), the list's change probe, and the writes that
//! create an issue ([`NewIssue`]) and change its title, body or state ([`IssueUpdate`]).
//!
//! API choice (docs.github.com for API version 2026-03-10, checked
//! 2026-12-04):
//!
//! - List: GraphQL `repository.issues` (`graphql/issue_list.graphql`), which also says
//!   whether issues are enabled and what the viewer may do. GraphQL has no ETags, so the
//!   state layer refreshes it only when the REST probe
//!   `GET /repos/{owner}/{repo}/issues?state=all&sort=updated&direction=desc&per_page=1`
//!   (conditional; a 304 is free) reports a change.
//! - Qualifier filters and the "assigned to me / created by me / mentioned" tabs: GraphQL
//!   `search(type: ISSUE_ADVANCED)` (`graphql/issue_search.graphql`) with
//!   `repo:<owner>/<name> is:issue` prepended ([`IssueSearch`]).
//! - Each row keeps its raw JSON ([`IssuePage::rows`]) for the cache's `issues` table;
//!   [`IssueSummary::from_row_json`] decodes it again.
//! - Pinned issues (at most three) come with the first page of the list, in the same query
//!   (`repository.pinnedIssues`): they cost no request of their own. A later page leaves
//!   them out (`@include(if: $pinned)`).
//! - Detail: GraphQL `repository.issue` with the first `timelineItems` page
//!   (`graphql/issue_detail.graphql`), then `graphql/issue_timeline.graphql` for the rest.
//!   The first query also reads the sub-issues (`subIssues`, 50), the dependencies
//!   (`blockedBy`, `blocking`, 20 each), the issue field values (`issueFieldValues`) and the
//!   linked branches (`linkedBranches`), so the sidebar needs no second round trip.
//!   Timeline items decode with the shared types of [`crate::timeline`].
//! - Every field added after a body was cached decodes as absent (`serde(default)`), so a
//!   cache written by an older build still reads.
//! - Writes, built as [`WriteRequest`]s for the per-account write queue: REST
//!   `POST /repos/{owner}/{repo}/issues` and
//!   `PATCH /repos/{owner}/{repo}/issues/{issue_number}` (`state`, `state_reason`:
//!   `completed`, `not_planned`, `duplicate` with `duplicate_issue_id`, `reopened`).
//!   Comments, labels, assignees and the milestone use the shared conversation endpoints
//!   ([`Client::add_labels`] and the comment calls), which serve issues and pull requests
//!   alike.
//!
//! # Older servers
//!
//! A GitHub Enterprise Server whose schema lacks any field, type, argument or enum value a
//! document uses refuses the whole document ([`ApiError::Unsupported`]), and several of the
//! fields above are newer than most releases. From the schemas GitHub publishes per release
//! (`docs.github.com/public/ghes-<version>/schema.docs-enterprise.graphql`, and the
//! `github/docs` history for retired releases; each document validated against 3.16 to 3.23
//! on 2026-12-13): the last issue field value type arrived in 3.22, issue field values in
//! 3.21, dependencies (`blockedBy`, `blocking`) in 3.19, the issue type events in 3.18, the
//! issue type and the advanced issue search in 3.17. So the full detail is accepted from
//! 3.22, and the full list, search and filtered list from 3.17.
//!
//! Every issue read therefore has a second, basic document (`graphql/*_basic.graphql`): the
//! query without the extras, which 3.17 and later accept (a test checks them against the
//! 3.17 schema). The reads fall back to it
//! after one schema refusal, remembered per host for the run
//! ([`Client::graphql_or_basic`](crate::Client), whose module has the rules). The row
//! documents (list, search, filtered list) and the detail documents (detail, timeline
//! pages) are remembered apart ([`DocumentKind`]), because a server can take one and refuse
//! the other.
//!
//! A basic answer decodes into the same models with the extras absent (empty lists,
//! `None`), exactly like a body cached before the extras existed, so views leave their
//! sections out and nothing else changes: no pinned issues and no type on a row; no
//! sub-issue, dependency or field lists, no linked branches and no newer timeline items in
//! a detail, and no [`IssueDetail::default_branch_oid`], so "Create branch" makes the branch
//! locally.
//!
//! No document asks for `Issue.viewerCanAssign`: it exists only from 3.23 on, and that one
//! field would make every earlier release refuse the detail. [`IssueViewer::can_assign`]
//! follows `viewerCanLabel` everywhere instead; GitHub gives both to the same people (the
//! triage role and above).
//!
//! Issues disabled on the repository: the list and detail report it
//! (`has_issues_enabled`), and a create answers 410 Gone ([`ApiError::Http`] with that
//! status), which the state layer words as "Issues are turned off for this repository".

use chrono::{DateTime, Utc};
use http::Method;
use serde::{Deserialize, Serialize};

use crate::client::{FromBody, decode};
use crate::error::ApiError;
use crate::graphql::{GraphQlOperation, OperationKind};
use crate::labels::{Label, Milestone};
use crate::older_servers::{DocumentKind, Documents};
use crate::pulls::Subscription;
use crate::repos::RepoRef;
use crate::timeline::{
    Actor, CloseReason, LockReason, Reaction, Reference, TimelineItem, WireItem, WirePageInfo,
    WireReactionGroup, WireSubject, decode_items, reactions,
};
use crate::{Client, WriteRequest};

/// Whether an issue is open, or closed and why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssueState {
    /// Open.
    Open,
    /// Closed; the reason when GitHub recorded one (older issues have none, which reads as
    /// completed).
    Closed(Option<CloseReason>),
}

impl IssueState {
    /// Whether the issue is open.
    pub fn is_open(self) -> bool {
        matches!(self, IssueState::Open)
    }
}

/// How far an issue's sub-issues are done ("2/5" in the list).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubIssueProgress {
    /// Closed as completed.
    pub completed: u64,
    /// All sub-issues; at least 1 (an issue without sub-issues has no progress).
    pub total: u64,
}

/// The colour GitHub gives an issue type (`IssueTypeColor`); views map it to a theme colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum IssueTypeColor {
    /// Blue.
    Blue,
    /// Gray.
    Gray,
    /// Green.
    Green,
    /// Orange.
    Orange,
    /// Pink.
    Pink,
    /// Purple.
    Purple,
    /// Red.
    Red,
    /// Yellow.
    Yellow,
    /// A colour GitHub added after this client was written; drawn as gray.
    #[serde(other)]
    Other,
}

/// An issue's type (`Bug`, `Feature`), when its organisation uses types.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Deserialize)]
pub struct IssueType {
    /// The type's name, which the `type:` qualifier takes.
    pub name: String,
    /// Its colour.
    #[serde(default = "IssueType::default_color")]
    pub color: IssueTypeColor,
}

impl IssueType {
    fn default_color() -> IssueTypeColor {
        IssueTypeColor::Gray
    }
}

/// A sub-issue or a dependency (an issue this one is blocked by or blocks), as the detail's
/// sidebar lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelatedIssue {
    /// The issue: number, title, state and repository.
    pub issue: Reference,
    /// Its own sub-issue progress, when it has sub-issues.
    pub sub_issues: Option<SubIssueProgress>,
}

/// One issue field with a value on an issue: its name and the value as words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueFieldValue {
    /// The field's name (`Priority`, `Due date`).
    pub name: String,
    /// The value as GitHub stores it: text, a number without a needless `.0`, a date
    /// (`2026-12-31`), an option's name, or several options' names joined by `, `.
    pub value: String,
}

/// A branch linked to an issue on GitHub ("Development").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkedBranch {
    /// The branch name, without `refs/heads/`.
    pub name: String,
    /// `owner/name` of the repository holding it (a fork can hold one).
    pub repository: String,
}

/// A list of related issues with how many there are in all.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RelatedIssues {
    /// The first page (50 sub-issues, 20 dependencies).
    pub issues: Vec<RelatedIssue>,
    /// How many there are in all; more than `issues.len()` when GitHub has more.
    pub total: u64,
}

impl RelatedIssues {
    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.total == 0 && self.issues.is_empty()
    }
}

/// What the signed-in user may do in a repository, from GraphQL's `viewerPermission`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum RepoPermission {
    /// No access reported (anonymous, or a permission this client does not know).
    #[default]
    None,
    /// Read: open issues and comment.
    Read,
    /// Triage: also labels, assignees, closing.
    Triage,
    /// Write, maintain or admin: also milestones, and blank issues when templates forbid
    /// them.
    Write,
}

impl RepoPermission {
    /// Whether the user may push (write, maintain or admin).
    pub fn can_write(self) -> bool {
        self >= RepoPermission::Write
    }
}

/// An issue as a list row shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueSummary {
    /// The number (`#231`).
    pub number: u64,
    /// The REST id, which marking another issue as its duplicate takes.
    pub database_id: Option<u64>,
    /// The title.
    pub title: String,
    /// The issue's page.
    pub url: String,
    /// Open, or closed and why.
    pub state: IssueState,
    /// The author; `None` for a deleted account.
    pub author: Option<Actor>,
    /// Up to ten labels.
    pub labels: Vec<Label>,
    /// Up to five assignees.
    pub assignees: Vec<Actor>,
    /// How many comments it has.
    pub comments: u64,
    /// The milestone's title.
    pub milestone: Option<String>,
    /// Sub-issue progress, when it has sub-issues.
    pub sub_issues: Option<SubIssueProgress>,
    /// The issue's type, when its organisation uses types.
    pub issue_type: Option<IssueType>,
    /// When it was opened.
    pub created_at: DateTime<Utc>,
    /// Last activity.
    pub updated_at: DateTime<Utc>,
}

/// Which issues [`Client::issue_list`] lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IssueStates {
    /// Open issues.
    Open,
    /// Closed issues.
    Closed,
    /// Both.
    All,
}

/// One page of issues, with what the repository allows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssuePage {
    /// The issues, most recently updated first (search: GitHub's best match order unless the
    /// query sorts).
    pub issues: Vec<IssueSummary>,
    /// How many issues match in all.
    pub total: u64,
    /// The cursor of the next page; `None` on the last.
    pub next: Option<String>,
    /// Whether the repository has issues turned on (always `true` for a search page, which
    /// cannot tell).
    pub has_issues_enabled: bool,
    /// The signed-in user's permission (`None` for a search page).
    pub permission: RepoPermission,
    /// The raw JSON of each issue's row, in the same order as `issues`, for the cache.
    pub rows: Vec<String>,
}

/// A repository's pinned issues, read with the first page of its issue list
/// ([`Client::issue_list_with_pinned`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PinnedIssues {
    /// The pinned issues, in GitHub's order (at most three).
    pub issues: Vec<IssueSummary>,
    /// The raw JSON of each one's row, parallel to `issues`, for the cache.
    pub rows: Vec<String>,
}

impl IssueSummary {
    /// Decodes a row cached from [`IssuePage::rows`].
    pub fn from_row_json(json: &str) -> Result<IssueSummary, ApiError> {
        let row: WireRow = decode(IssueList::NAME, json.as_bytes())?;
        Ok(IssueSummary::from(row))
    }
}

/// A search within one repository's issues.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueSearch {
    /// The repository.
    pub repo: RepoRef,
    /// The user's qualifiers and words (`label:bug author:@me crash`). `repo:` and
    /// `is:issue` are added; a `repo:`, `org:` or `user:` the user typed is dropped so the
    /// search stays inside this repository.
    pub query: String,
}

impl IssueSearch {
    /// The query string GitHub receives.
    pub fn github_query(&self) -> String {
        let own: Vec<&str> = self
            .query
            .split_whitespace()
            .filter(|word| {
                let lower = word.to_ascii_lowercase();
                !(lower.starts_with("repo:")
                    || lower.starts_with("org:")
                    || lower.starts_with("user:")
                    || lower == "is:pr"
                    || lower == "type:pr"
                    || lower == "is:issue"
                    || lower == "type:issue")
            })
            .collect();
        let mut query = format!("repo:{}/{} is:issue", self.repo.owner, self.repo.name);
        for word in own {
            query.push(' ');
            query.push_str(word);
        }
        query
    }
}

/// An issue with everything its detail view shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueDetail {
    /// The GraphQL node id.
    pub id: String,
    /// The row data (number, title, state, labels, assignees …) as of this read.
    pub summary: IssueSummary,
    /// The description (Markdown).
    pub body: String,
    /// GitHub's rendering of the description to HTML (`bodyHTML`), read only for the image
    /// proxy URLs it carries; empty when the server did not send it.
    pub body_html: String,
    /// Whether the description was edited.
    pub edited: bool,
    /// Every label (up to fifty) with descriptions.
    pub labels: Vec<Label>,
    /// Every assignee (up to twenty).
    pub assignees: Vec<Actor>,
    /// The milestone.
    pub milestone: Option<Milestone>,
    /// The parent issue, when this is a sub-issue.
    pub parent: Option<Reference>,
    /// Its sub-issues (the first 50), each with its own progress.
    pub sub_issues: RelatedIssues,
    /// The issues blocking this one (the first 20).
    pub blocked_by: RelatedIssues,
    /// The issues this one blocks (the first 20).
    pub blocking: RelatedIssues,
    /// The issue fields that have a value, in GitHub's order.
    pub fields: Vec<IssueFieldValue>,
    /// Branches linked to the issue on GitHub.
    pub linked_branches: Vec<LinkedBranch>,
    /// Pull requests that close it when merged (open, merged and closed ones).
    pub linked_pulls: Vec<Reference>,
    /// Locked conversations take comments only from collaborators: `Some` with GitHub's
    /// reason when locked ([`LockReason::Unknown`] when it gave none).
    pub locked: Option<LockReason>,
    /// Whether it is pinned above the repository's issue list; `None` when the server did not
    /// say (the basic document leaves it out).
    pub pinned: Option<bool>,
    /// The viewer's notification subscription; `None` when they cannot change it (signed in
    /// with a token GitHub does not let subscribe) or in an answer cached before it was read.
    pub subscription: Option<Subscription>,
    /// Reactions on the description.
    pub reactions: Vec<Reaction>,
    /// The conversation, oldest first (up to [`MAX_ISSUE_TIMELINE_PAGES`] pages of 100).
    pub timeline: Vec<TimelineItem>,
    /// How many timeline items GitHub has in all; more than `timeline.len()` when capped.
    pub timeline_total: u64,
    /// What the signed-in user may do.
    pub viewer: IssueViewer,
    /// Whether the repository has issues turned on.
    pub has_issues_enabled: bool,
    /// The repository's default branch, which "Create branch for this issue" starts from;
    /// `None` for an empty repository.
    pub default_branch: Option<String>,
    /// The default branch's head commit as GitHub last reported it: where a branch linked
    /// on GitHub starts (`createLinkedBranch`).
    pub default_branch_oid: Option<String>,
}

/// The signed-in user's abilities on one issue, as GitHub reports them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent permissions GitHub reports one by one"
)]
pub struct IssueViewer {
    /// Edit the title and description.
    pub can_update: bool,
    /// Close it.
    pub can_close: bool,
    /// Reopen it.
    pub can_reopen: bool,
    /// Change labels.
    pub can_label: bool,
    /// Change assignees: the same as `can_label`, which needs the same role (module docs,
    /// "Older servers").
    pub can_assign: bool,
    /// React.
    pub can_react: bool,
    /// The repository permission.
    pub permission: RepoPermission,
}

/// At most this many timeline pages of 100 are read for one issue.
pub const MAX_ISSUE_TIMELINE_PAGES: usize = 10;

/// An issue to create (`POST /repos/{owner}/{repo}/issues`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NewIssue {
    /// The title.
    pub title: String,
    /// The body (Markdown).
    pub body: String,
    /// Label names (GitHub drops them silently without push access).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub labels: Vec<String>,
    /// Assignee logins (likewise).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub assignees: Vec<String>,
    /// The milestone number (likewise).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub milestone: Option<u64>,
    /// The issue type's name (likewise).
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub issue_type: Option<String>,
}

/// A created issue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedIssue {
    /// Its number.
    pub number: u64,
    /// Its page.
    pub url: String,
}

/// A change to an issue (`PATCH /repos/{owner}/{repo}/issues/{issue_number}`): only the
/// fields that are set are sent.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IssueUpdate {
    /// A new title.
    pub title: Option<String>,
    /// A new description.
    pub body: Option<String>,
    /// Close or reopen.
    pub state: Option<StateChange>,
}

/// Closing (with a reason) or reopening an issue. The target state is sent explicitly, so a
/// change someone else made meanwhile is not toggled back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateChange {
    /// Close as completed.
    CloseCompleted,
    /// Close as not planned.
    CloseNotPlanned,
    /// Close as a duplicate of the issue with this REST id.
    CloseDuplicate {
        /// The original issue's REST id ([`IssueSummary::database_id`]).
        duplicate_of: u64,
    },
    /// Reopen.
    Reopen,
}

impl StateChange {
    /// The state the issue is in after the change.
    pub fn result(self) -> IssueState {
        match self {
            StateChange::CloseCompleted => IssueState::Closed(Some(CloseReason::Completed)),
            StateChange::CloseNotPlanned => IssueState::Closed(Some(CloseReason::NotPlanned)),
            StateChange::CloseDuplicate { .. } => IssueState::Closed(Some(CloseReason::Duplicate)),
            StateChange::Reopen => IssueState::Open,
        }
    }
}

impl NewIssue {
    /// The write that creates this issue in `repo`, for the write queue
    /// ([`Client::write`]). Decode its answer with [`CreatedIssue::from_response`]; a 410
    /// Gone ([`ApiError::Http`]) means issues are turned off.
    pub fn write(&self, repo: &RepoRef) -> WriteRequest {
        let body = serde_json::to_value(self).unwrap_or_else(|_| {
            debug_assert!(false, "a NewIssue always serialises");
            serde_json::Value::Null
        });
        WriteRequest::rest(
            Method::POST,
            &["repos", &repo.owner, &repo.name, "issues"],
            Some(body),
        )
    }
}

impl CreatedIssue {
    /// Decodes the answer to [`NewIssue::write`].
    pub fn from_response(body: &[u8]) -> Result<CreatedIssue, ApiError> {
        let created: WireCreated = decode(CREATE_ROUTE, body)?;
        Ok(CreatedIssue {
            number: created.number,
            url: created.html_url,
        })
    }
}

impl IssueUpdate {
    /// The write that applies this change to issue `number` of `repo`, for the write queue
    /// ([`Client::write`]). Decode its answer with [`IssueUpdate::state_after`].
    pub fn write(&self, repo: &RepoRef, number: u64) -> WriteRequest {
        WriteRequest::rest(
            Method::PATCH,
            &[
                "repos",
                &repo.owner,
                &repo.name,
                "issues",
                &number.to_string(),
            ],
            Some(self.payload()),
        )
    }

    /// The issue's state in the answer to [`IssueUpdate::write`].
    pub fn state_after(body: &[u8]) -> Result<IssueState, ApiError> {
        let updated: WireUpdated = decode(UPDATE_ROUTE, body)?;
        Ok(updated.state())
    }

    /// The PATCH body.
    fn payload(&self) -> serde_json::Value {
        let mut body = serde_json::Map::new();
        if let Some(title) = &self.title {
            body.insert("title".to_owned(), title.clone().into());
        }
        if let Some(text) = &self.body {
            body.insert("body".to_owned(), text.clone().into());
        }
        if let Some(change) = self.state {
            let (state, reason) = match change {
                StateChange::CloseCompleted => ("closed", "completed"),
                StateChange::CloseNotPlanned => ("closed", "not_planned"),
                StateChange::CloseDuplicate { duplicate_of } => {
                    body.insert("duplicate_issue_id".to_owned(), duplicate_of.into());
                    ("closed", "duplicate")
                }
                StateChange::Reopen => ("open", "reopened"),
            };
            body.insert("state".to_owned(), state.into());
            body.insert("state_reason".to_owned(), reason.into());
        }
        serde_json::Value::Object(body)
    }
}

const CREATE_ROUTE: &str = "POST /repos/{owner}/{repo}/issues";
const UPDATE_ROUTE: &str = "PATCH /repos/{owner}/{repo}/issues/{issue_number}";

impl FromBody for IssueDetail {
    /// Decodes a cached detail: the `data` of an `IssueDetail` query response, whose
    /// timeline holds every page read.
    fn from_body(body: &[u8]) -> Result<IssueDetail, ApiError> {
        let data: DetailData = decode(IssueDetailQuery::NAME, body)?;
        data.detail()
    }
}

impl Client {
    /// One page of the repository's issues in `states`, most recently updated first,
    /// starting after `after` (a previous page's [`IssuePage::next`]).
    #[tracing::instrument(skip_all)]
    pub async fn issue_list(
        &self,
        repo: &RepoRef,
        states: IssueStates,
        after: Option<&str>,
    ) -> Result<IssuePage, ApiError> {
        Ok(self.issue_list_query(repo, states, after).await?.0)
    }

    /// The first page of the repository's issues in `states` with the repository's pinned
    /// issues, which the same query reads (no request of its own).
    #[tracing::instrument(skip_all)]
    pub async fn issue_list_with_pinned(
        &self,
        repo: &RepoRef,
        states: IssueStates,
    ) -> Result<(IssuePage, PinnedIssues), ApiError> {
        self.issue_list_query(repo, states, None).await
    }

    async fn issue_list_query(
        &self,
        repo: &RepoRef,
        states: IssueStates,
        after: Option<&str>,
    ) -> Result<(IssuePage, PinnedIssues), ApiError> {
        let states = match states {
            IssueStates::Open => Some(vec!["OPEN"]),
            IssueStates::Closed => Some(vec!["CLOSED"]),
            IssueStates::All => None,
        };
        let (data, _) = self
            .graphql_or_basic::<IssueList, IssueListBasic>(
                DocumentKind::IssueRows,
                &ListVariables {
                    owner: repo.owner.clone(),
                    name: repo.name.clone(),
                    states,
                    after: after.map(str::to_owned),
                    pinned: after.is_none(),
                },
            )
            .await?;
        data.page()
    }

    /// One page of a search inside one repository's issues.
    #[tracing::instrument(skip_all)]
    pub async fn issue_search(
        &self,
        search: &IssueSearch,
        after: Option<&str>,
    ) -> Result<IssuePage, ApiError> {
        let (data, _) = self
            .graphql_or_basic::<IssueSearchQuery, IssueSearchBasic>(
                DocumentKind::IssueRows,
                &SearchVariables {
                    query: search.github_query(),
                    after: after.map(str::to_owned),
                },
            )
            .await?;
        let search = data.search;
        let (issues, rows) = decode_rows(search.nodes.into_iter().flatten().filter(|node| {
            node.get("__typename").and_then(serde_json::Value::as_str) == Some("Issue")
        }))?;
        Ok(IssuePage {
            issues,
            total: search.issue_count,
            next: search.page_info.next(),
            has_issues_enabled: true,
            permission: RepoPermission::None,
            rows,
        })
    }

    /// An issue with its whole conversation (up to [`MAX_ISSUE_TIMELINE_PAGES`] pages). Returns
    /// the detail and the raw `data` to cache, with every timeline page merged into it, so
    /// [`FromBody`] restores the same detail. [`ApiError::NotFound`] when the issue does not
    /// exist, is a pull request, or the token cannot see it.
    #[tracing::instrument(skip_all)]
    pub async fn issue_detail(
        &self,
        repo: &RepoRef,
        number: u64,
    ) -> Result<(IssueDetail, serde_json::Value), ApiError> {
        self.issue_detail_progressive(repo, number, |_| {}).await
    }

    /// [`Client::issue_detail`], handing `partial` the issue with its first timeline page
    /// when more pages are still to come, so a screen can draw it after one round trip.
    #[tracing::instrument(skip_all)]
    pub async fn issue_detail_progressive(
        &self,
        repo: &RepoRef,
        number: u64,
        mut partial: impl FnMut(IssueDetail) + Send,
    ) -> Result<(IssueDetail, serde_json::Value), ApiError> {
        // The documents that answer the first page read the later ones: a host that takes
        // the full detail takes the full timeline, which selects a subset of it.
        let (mut raw, documents) = self
            .graphql_or_basic::<IssueDetailQuery, IssueDetailBasic>(
                DocumentKind::IssueDetail,
                &DetailVariables {
                    owner: repo.owner.clone(),
                    name: repo.name.clone(),
                    number,
                },
            )
            .await?;
        let first: DetailData =
            serde_json::from_value(raw.clone()).map_err(|source| ApiError::Decode {
                route: IssueDetailQuery::NAME,
                source,
            })?;
        let mut cursor = first
            .repository
            .as_ref()
            .and_then(|repository| repository.issue.as_ref())
            .and_then(|issue| {
                let info = &issue.timeline_items.page_info;
                info.end_cursor.clone().filter(|_| info.has_next_page)
            });
        if cursor.is_some()
            && let Ok(detail) = first.detail()
        {
            partial(detail);
        }
        let mut extra_nodes = Vec::new();
        let mut pages = 1;
        while let Some(after) = cursor.take() {
            if pages >= MAX_ISSUE_TIMELINE_PAGES {
                break;
            }
            let variables = TimelineVariables {
                owner: repo.owner.clone(),
                name: repo.name.clone(),
                number,
                after,
            };
            let page = match documents {
                Documents::Full => self.graphql::<IssueTimeline>(&variables).await?,
                Documents::Basic => self.graphql::<IssueTimelineBasic>(&variables).await?,
            };
            let Some(items) = page.pointer("/repository/issue/timelineItems").cloned() else {
                break;
            };
            let connection: RawConnection =
                serde_json::from_value(items).map_err(|source| ApiError::Decode {
                    route: IssueTimeline::NAME,
                    source,
                })?;
            cursor = connection.page_info.next();
            extra_nodes.extend(connection.nodes);
            pages += 1;
        }
        // Keep one body for the cache: the first response with every page's nodes.
        if let Some(serde_json::Value::Array(nodes)) =
            raw.pointer_mut("/repository/issue/timelineItems/nodes")
        {
            nodes.extend(extra_nodes);
        }
        let merged: DetailData =
            serde_json::from_value(raw.clone()).map_err(|source| ApiError::Decode {
                route: IssueDetailQuery::NAME,
                source,
            })?;
        Ok((merged.detail()?, raw))
    }
}

impl WriteRequest {
    /// Pins the issue with node id `issue_id` above its repository's issue list (GraphQL
    /// only). GitHub refuses a fourth pinned issue.
    pub fn pin_issue(issue_id: &str) -> WriteRequest {
        issue_mutation(
            "PinIssue",
            include_str!("graphql/pin_issue.graphql"),
            issue_id,
        )
    }

    /// Unpins the issue with node id `issue_id`.
    pub fn unpin_issue(issue_id: &str) -> WriteRequest {
        issue_mutation(
            "UnpinIssue",
            include_str!("graphql/unpin_issue.graphql"),
            issue_id,
        )
    }
}

fn issue_mutation(operation: &str, document: &str, id: &str) -> WriteRequest {
    WriteRequest::GraphQl {
        operation: operation.to_owned(),
        document: document.to_owned(),
        variables: serde_json::json!({ "id": id }),
    }
}

/// `graphql/issue_list.graphql`.
struct IssueList;

impl GraphQlOperation for IssueList {
    const NAME: &'static str = "IssueList";
    const DOCUMENT: &'static str = include_str!("graphql/issue_list.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = ListVariables;
    type Data = ListData;
}

/// `graphql/issue_list_basic.graphql`.
struct IssueListBasic;

impl GraphQlOperation for IssueListBasic {
    const NAME: &'static str = "IssueListBasic";
    const DOCUMENT: &'static str = include_str!("graphql/issue_list_basic.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = ListVariables;
    type Data = ListData;
}

/// `graphql/issue_search.graphql`.
struct IssueSearchQuery;

impl GraphQlOperation for IssueSearchQuery {
    const NAME: &'static str = "IssueSearch";
    const DOCUMENT: &'static str = include_str!("graphql/issue_search.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = SearchVariables;
    type Data = SearchData;
}

/// `graphql/issue_search_basic.graphql`.
struct IssueSearchBasic;

impl GraphQlOperation for IssueSearchBasic {
    const NAME: &'static str = "IssueSearchBasic";
    const DOCUMENT: &'static str = include_str!("graphql/issue_search_basic.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = SearchVariables;
    type Data = SearchData;
}

/// `graphql/issue_detail.graphql`.
struct IssueDetailQuery;

impl GraphQlOperation for IssueDetailQuery {
    const NAME: &'static str = "IssueDetail";
    const DOCUMENT: &'static str = include_str!("graphql/issue_detail.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = DetailVariables;
    type Data = serde_json::Value;
}

/// `graphql/issue_detail_basic.graphql`.
struct IssueDetailBasic;

impl GraphQlOperation for IssueDetailBasic {
    const NAME: &'static str = "IssueDetailBasic";
    const DOCUMENT: &'static str = include_str!("graphql/issue_detail_basic.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = DetailVariables;
    type Data = serde_json::Value;
}

/// `graphql/issue_timeline.graphql`.
struct IssueTimeline;

impl GraphQlOperation for IssueTimeline {
    const NAME: &'static str = "IssueTimeline";
    const DOCUMENT: &'static str = include_str!("graphql/issue_timeline.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = TimelineVariables;
    type Data = serde_json::Value;
}

/// `graphql/issue_timeline_basic.graphql`.
struct IssueTimelineBasic;

impl GraphQlOperation for IssueTimelineBasic {
    const NAME: &'static str = "IssueTimelineBasic";
    const DOCUMENT: &'static str = include_str!("graphql/issue_timeline_basic.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = TimelineVariables;
    type Data = serde_json::Value;
}

#[derive(Serialize)]
struct ListVariables {
    owner: String,
    name: String,
    states: Option<Vec<&'static str>>,
    after: Option<String>,
    /// Whether the pinned issues are read too: with the first page only. The basic document
    /// declares no such variable and never reads them.
    pinned: bool,
}

#[derive(Serialize)]
struct SearchVariables {
    query: String,
    after: Option<String>,
}

#[derive(Serialize)]
struct DetailVariables {
    owner: String,
    name: String,
    number: u64,
}

#[derive(Serialize)]
struct TimelineVariables {
    owner: String,
    name: String,
    number: u64,
    after: String,
}

#[derive(Deserialize)]
struct ListData {
    repository: Option<ListRepository>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListRepository {
    has_issues_enabled: bool,
    viewer_permission: Option<WirePermission>,
    issues: WireRowConnection,
    #[serde(default)]
    pinned_issues: Option<WireNodes<WirePinned>>,
}

/// A `PinnedIssue`, kept raw so its row can be cached like a list row.
#[derive(Deserialize)]
struct WirePinned {
    issue: serde_json::Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireRowConnection {
    total_count: u64,
    page_info: WirePageInfo,
    nodes: Vec<Option<serde_json::Value>>,
}

impl ListData {
    fn page(self) -> Result<(IssuePage, PinnedIssues), ApiError> {
        let repository = self.repository.ok_or(ApiError::NotFound)?;
        let (issues, rows) = decode_rows(repository.issues.nodes.into_iter().flatten())?;
        let (pinned, pinned_rows) = decode_rows(
            repository
                .pinned_issues
                .map_or_default(WireNodes::into_vec)
                .into_iter()
                .map(|pinned| pinned.issue),
        )?;
        let pinned = PinnedIssues {
            issues: pinned,
            rows: pinned_rows,
        };
        let page = IssuePage {
            issues,
            rows,
            total: repository.issues.total_count,
            next: repository.issues.page_info.next(),
            has_issues_enabled: repository.has_issues_enabled,
            permission: permission(repository.viewer_permission),
        };
        Ok((page, pinned))
    }
}

#[derive(Deserialize)]
struct SearchData {
    search: WireSearch,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireSearch {
    issue_count: u64,
    page_info: WirePageInfo,
    nodes: Vec<Option<serde_json::Value>>,
}

/// Decodes raw issue row nodes, keeping each one's JSON text for the cache.
fn decode_rows(
    nodes: impl Iterator<Item = serde_json::Value>,
) -> Result<(Vec<IssueSummary>, Vec<String>), ApiError> {
    let mut issues = Vec::new();
    let mut rows = Vec::new();
    for node in nodes {
        let row: WireRow =
            serde_json::from_value(node.clone()).map_err(|source| ApiError::Decode {
                route: IssueList::NAME,
                source,
            })?;
        issues.push(IssueSummary::from(row));
        rows.push(node.to_string());
    }
    Ok((issues, rows))
}

/// GraphQL's `RepositoryPermission`.
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum WirePermission {
    Admin,
    Maintain,
    Write,
    TriagePlus,
    Triage,
    Moderate,
    Read,
    #[serde(other)]
    Unknown,
}

fn permission(wire: Option<WirePermission>) -> RepoPermission {
    match wire {
        Some(WirePermission::Admin | WirePermission::Maintain | WirePermission::Write) => {
            RepoPermission::Write
        }
        Some(WirePermission::TriagePlus | WirePermission::Triage) => RepoPermission::Triage,
        Some(WirePermission::Moderate | WirePermission::Read) => RepoPermission::Read,
        Some(WirePermission::Unknown) | None => RepoPermission::None,
    }
}

/// GraphQL's `IssueState`.
#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum WireState {
    Open,
    Closed,
    #[serde(other)]
    Unknown,
}

fn issue_state(state: WireState, reason: Option<CloseReason>) -> IssueState {
    match state {
        WireState::Open => IssueState::Open,
        // An unknown state reads as closed, like the other state mappings of this crate.
        WireState::Closed | WireState::Unknown => {
            IssueState::Closed(reason.filter(|reason| !matches!(reason, CloseReason::Reopened)))
        }
    }
}

/// GraphQL's `BigInt`, a string on github.com (a number on some servers).
#[derive(Deserialize)]
#[serde(untagged)]
enum WireId {
    Text(String),
    Number(u64),
}

fn id_value(id: Option<WireId>) -> Option<u64> {
    match id? {
        WireId::Text(text) => text.parse().ok(),
        WireId::Number(number) => Some(number),
    }
}

#[derive(Deserialize)]
struct WireNodes<T> {
    nodes: Vec<Option<T>>,
}

impl<T> WireNodes<T> {
    fn into_vec(self) -> Vec<T> {
        self.nodes.into_iter().flatten().collect()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireTotalCount {
    total_count: u64,
}

#[derive(Deserialize)]
struct WireTitle {
    title: String,
}

#[derive(Deserialize)]
struct WireSubIssues {
    total: u64,
    completed: u64,
}

/// The `IssueRow` fragment.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireRow {
    number: u64,
    full_database_id: Option<WireId>,
    title: String,
    url: String,
    state: WireState,
    state_reason: Option<CloseReason>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    author: Option<Actor>,
    labels: Option<WireNodes<Label>>,
    assignees: WireNodes<Actor>,
    comments: WireTotalCount,
    milestone: Option<WireTitle>,
    sub_issues_summary: Option<WireSubIssues>,
    #[serde(default)]
    issue_type: Option<IssueType>,
}

impl From<WireRow> for IssueSummary {
    fn from(row: WireRow) -> IssueSummary {
        IssueSummary {
            number: row.number,
            database_id: id_value(row.full_database_id),
            title: row.title,
            url: row.url,
            state: issue_state(row.state, row.state_reason),
            author: row.author,
            labels: row.labels.map_or_default(WireNodes::into_vec),
            assignees: row.assignees.into_vec(),
            comments: row.comments.total_count,
            milestone: row.milestone.map(|milestone| milestone.title),
            sub_issues: sub_issues(row.sub_issues_summary),
            issue_type: row.issue_type,
            created_at: row.created_at,
            updated_at: row.updated_at,
        }
    }
}

fn sub_issues(summary: Option<WireSubIssues>) -> Option<SubIssueProgress> {
    summary
        .filter(|summary| summary.total > 0)
        .map(|summary| SubIssueProgress {
            completed: summary.completed.min(summary.total),
            total: summary.total,
        })
}

#[derive(Deserialize)]
struct DetailData {
    repository: Option<DetailRepository>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DetailRepository {
    has_issues_enabled: bool,
    viewer_permission: Option<WirePermission>,
    default_branch_ref: Option<WireBranchRef>,
    issue: Option<WireIssue>,
}

#[derive(Deserialize)]
struct WireBranchRef {
    name: String,
    #[serde(default)]
    target: Option<WireTarget>,
}

#[derive(Deserialize)]
struct WireTarget {
    oid: Option<String>,
}

/// A `subIssues`, `blockedBy` or `blocking` connection page.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireRelatedConnection {
    total_count: u64,
    nodes: Vec<Option<WireRelated>>,
}

impl WireRelatedConnection {
    fn related(connection: Option<WireRelatedConnection>) -> RelatedIssues {
        connection.map_or_default(|connection| RelatedIssues {
            total: connection.total_count,
            issues: connection
                .nodes
                .into_iter()
                .flatten()
                .map(|related| RelatedIssue {
                    issue: related.subject.reference(),
                    sub_issues: sub_issues(related.sub_issues_summary),
                })
                .collect(),
        })
    }
}

/// The `RelatedIssue` fragment.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireRelated {
    #[serde(flatten)]
    subject: WireSubject,
    sub_issues_summary: Option<WireSubIssues>,
}

/// An `IssueFieldValue`; the members' `value` fields are aliased by type.
#[derive(Deserialize)]
struct WireFieldValue {
    field: Option<WireFieldName>,
    text: Option<String>,
    number: Option<f64>,
    date: Option<String>,
    option: Option<String>,
    options: Option<Vec<WireFieldName>>,
}

#[derive(Deserialize)]
struct WireFieldName {
    name: Option<String>,
}

impl WireFieldValue {
    /// The field's name and value, or `None` for a value without either (a field deleted
    /// since, or a value type this client does not know).
    fn value(self) -> Option<IssueFieldValue> {
        let name = self.field?.name?;
        let value = if let Some(text) = self.text {
            text
        } else if let Some(number) = self.number {
            number_words(number)
        } else if let Some(date) = self.date {
            date
        } else if let Some(option) = self.option {
            option
        } else {
            let names: Vec<String> = self
                .options?
                .into_iter()
                .filter_map(|option| option.name)
                .collect();
            names.join(", ")
        };
        (!value.trim().is_empty()).then_some(IssueFieldValue { name, value })
    }
}

/// A number field's value as words: `3`, not `3.0`; `2.5` as is.
fn number_words(number: f64) -> String {
    if number.fract() == 0.0 && number.abs() < 1e15 {
        format!("{number:.0}")
    } else {
        number.to_string()
    }
}

#[derive(Deserialize)]
struct WireLinkedBranch {
    #[serde(rename = "ref")]
    reference: Option<WireLinkedRef>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireLinkedRef {
    name: String,
    repository: WireRepoName,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireRepoName {
    name_with_owner: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::struct_excessive_bools,
    reason = "mirrors GitHub's viewerCan* fields"
)]
struct WireIssue {
    id: String,
    full_database_id: Option<WireId>,
    number: u64,
    title: String,
    body: String,
    #[serde(default, rename = "bodyHTML")]
    body_html: String,
    url: String,
    state: WireState,
    state_reason: Option<CloseReason>,
    author: Option<Actor>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    last_edited_at: Option<DateTime<Utc>>,
    locked: bool,
    #[serde(default)]
    is_pinned: Option<bool>,
    #[serde(default)]
    viewer_can_subscribe: bool,
    #[serde(default)]
    viewer_subscription: Option<Subscription>,
    active_lock_reason: Option<LockReason>,
    labels: Option<WireNodes<Label>>,
    assignees: WireNodes<Actor>,
    milestone: Option<Milestone>,
    issue_type: Option<IssueType>,
    sub_issues_summary: Option<WireSubIssues>,
    parent: Option<WireSubject>,
    #[serde(default)]
    sub_issues: Option<WireRelatedConnection>,
    #[serde(default)]
    blocked_by: Option<WireRelatedConnection>,
    #[serde(default)]
    blocking: Option<WireRelatedConnection>,
    #[serde(default)]
    issue_field_values: Option<WireNodes<WireFieldValue>>,
    #[serde(default)]
    linked_branches: Option<WireNodes<WireLinkedBranch>>,
    closed_by_pull_requests_references: Option<WireNodes<WireSubject>>,
    viewer_can_update: bool,
    viewer_can_close: bool,
    viewer_can_reopen: bool,
    viewer_can_label: bool,
    viewer_can_react: bool,
    reaction_groups: Option<Vec<WireReactionGroup>>,
    timeline_items: WireTimelineItems,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireTimelineItems {
    total_count: u64,
    page_info: WirePageInfo,
    nodes: Vec<Option<WireItem>>,
}

/// A later timeline page, kept raw so its nodes can join the cached body.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawConnection {
    page_info: WirePageInfo,
    nodes: Vec<serde_json::Value>,
}

impl DetailData {
    fn detail(self) -> Result<IssueDetail, ApiError> {
        let repository = self.repository.ok_or(ApiError::NotFound)?;
        let issue = repository.issue.ok_or(ApiError::NotFound)?;
        let labels = issue.labels.map_or_default(WireNodes::into_vec);
        let assignees = issue.assignees.into_vec();
        let nodes = issue.timeline_items.nodes;
        let permission = permission(repository.viewer_permission);
        let summary = IssueSummary {
            number: issue.number,
            database_id: id_value(issue.full_database_id),
            title: issue.title,
            url: issue.url,
            state: issue_state(issue.state, issue.state_reason),
            author: issue.author,
            labels: labels.clone(),
            assignees: assignees.clone(),
            comments: 0,
            milestone: issue
                .milestone
                .as_ref()
                .map(|milestone| milestone.title.clone()),
            sub_issues: sub_issues(issue.sub_issues_summary),
            issue_type: issue.issue_type,
            created_at: issue.created_at,
            updated_at: issue.updated_at,
        };
        let timeline = decode_items(nodes);
        let comments = timeline
            .iter()
            .filter(|item| matches!(item, TimelineItem::Comment(_)))
            .count();
        Ok(IssueDetail {
            id: issue.id,
            summary: IssueSummary {
                comments: u64::try_from(comments).unwrap_or(u64::MAX),
                ..summary
            },
            body: issue.body,
            body_html: issue.body_html,
            edited: issue.last_edited_at.is_some(),
            labels,
            assignees,
            milestone: issue.milestone,
            parent: issue.parent.map(WireSubject::reference),
            sub_issues: WireRelatedConnection::related(issue.sub_issues),
            blocked_by: WireRelatedConnection::related(issue.blocked_by),
            blocking: WireRelatedConnection::related(issue.blocking),
            fields: issue
                .issue_field_values
                .map_or_default(WireNodes::into_vec)
                .into_iter()
                .filter_map(WireFieldValue::value)
                .collect(),
            linked_branches: issue
                .linked_branches
                .map_or_default(WireNodes::into_vec)
                .into_iter()
                .filter_map(|branch| branch.reference)
                .map(|reference| LinkedBranch {
                    name: reference.name,
                    repository: reference.repository.name_with_owner,
                })
                .collect(),
            linked_pulls: issue
                .closed_by_pull_requests_references
                .map_or_default(WireNodes::into_vec)
                .into_iter()
                .map(WireSubject::reference)
                .collect(),
            locked: issue
                .locked
                .then(|| issue.active_lock_reason.unwrap_or(LockReason::Unknown)),
            pinned: issue.is_pinned,
            subscription: issue
                .viewer_subscription
                .filter(|_| issue.viewer_can_subscribe),
            reactions: reactions(issue.reaction_groups),
            timeline,
            timeline_total: issue.timeline_items.total_count,
            viewer: IssueViewer {
                can_update: issue.viewer_can_update,
                can_close: issue.viewer_can_close,
                can_reopen: issue.viewer_can_reopen,
                can_label: issue.viewer_can_label,
                // Labels and assignees need the same repository role (triage).
                can_assign: issue.viewer_can_label,
                can_react: issue.viewer_can_react,
                permission,
            },
            has_issues_enabled: repository.has_issues_enabled,
            default_branch_oid: repository
                .default_branch_ref
                .as_ref()
                .and_then(|branch| branch.target.as_ref())
                .and_then(|target| target.oid.clone()),
            default_branch: repository.default_branch_ref.map(|branch| branch.name),
        })
    }
}

#[derive(Deserialize)]
struct WireCreated {
    number: u64,
    html_url: String,
}

#[derive(Deserialize)]
struct WireUpdated {
    state: String,
    state_reason: Option<String>,
}

impl WireUpdated {
    fn state(self) -> IssueState {
        if self.state == "open" {
            return IssueState::Open;
        }
        let reason = match self.state_reason.as_deref() {
            Some("completed") => Some(CloseReason::Completed),
            Some("not_planned") => Some(CloseReason::NotPlanned),
            Some("duplicate") => Some(CloseReason::Duplicate),
            Some(_) => Some(CloseReason::Unknown),
            None => None,
        };
        IssueState::Closed(reason)
    }
}

#[cfg(test)]
mod tests {
    use super::{IssueSearch, IssueUpdate, StateChange};
    use crate::repos::RepoRef;

    #[test]
    fn searches_stay_inside_the_repository() {
        let search = IssueSearch {
            repo: RepoRef::new("octo", "app"),
            query: "label:bug repo:other/x is:pr  crash org:evil".to_owned(),
        };
        assert_eq!(
            search.github_query(),
            "repo:octo/app is:issue label:bug crash"
        );
    }

    #[test]
    fn state_changes_send_state_and_reason() {
        let body = |change| {
            IssueUpdate {
                state: Some(change),
                ..IssueUpdate::default()
            }
            .payload()
        };
        assert_eq!(
            body(StateChange::CloseNotPlanned),
            serde_json::json!({ "state": "closed", "state_reason": "not_planned" })
        );
        assert_eq!(
            body(StateChange::CloseDuplicate { duplicate_of: 42 }),
            serde_json::json!({
                "state": "closed",
                "state_reason": "duplicate",
                "duplicate_issue_id": 42
            })
        );
        assert_eq!(
            body(StateChange::Reopen),
            serde_json::json!({ "state": "open", "state_reason": "reopened" })
        );
        assert_eq!(
            IssueUpdate {
                title: Some("New".to_owned()),
                ..IssueUpdate::default()
            }
            .payload(),
            serde_json::json!({ "title": "New" })
        );
    }
}
