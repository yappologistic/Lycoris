//! Issues in the state layer: the scopes the Issues screen renders ([`IssueListScope`] for a
//! tab and filter, [`IssueDetailScope`] for one issue, both over
//! [`ScopeSync`](crate::ScopeSync)), the repository's issue templates
//! ([`load_issue_templates`]), which request a list tab and filter make ([`IssueQuery`]),
//! qualifier completion for the filter field ([`complete_qualifier`]), the branch name a
//! "Create branch" proposes ([`branch_name_for_issue`]) and the link from that branch back to
//! its issue, which a later pull request's body turns into `Closes #n`
//! ([`issue_for_branch`], [`closing_reference`]).
//!
//! # Tabs and filters
//!
//! The Open and Closed tabs with an empty filter read the repository's issue list
//! (GraphQL `repository.issues`, refreshed only when the REST probe changes). Any other tab,
//! or any filter text, is a search inside the repository (`repo:` and `is:issue` are added by
//! [`IssueSearch`]): "Assigned to me" is `assignee:@me`, "Created by me" `author:@me`,
//! "Mentioned" `mentions:@me`, each limited to open issues unless the filter says otherwise.
//!
//! A filter the user typed or picked from the filter menus ([`IssueQuery::Filtered`]) asks
//! for its first page and, in the same request, how many issues match it open and closed
//! ([`IssueList::counts`]). It is read as GitHub's search syntax ([`SearchQuery`]) and sent
//! with single spaces between its terms, most recently updated first unless it sorts itself,
//! so a filtered list is ordered like the unfiltered one. A filter's answer is good for a
//! minute on show and focus and polled at the search cadence, like a pull request filter.
//!
//! # Older servers
//!
//! A GitHub Enterprise Server whose schema refuses a full issue document is read with the
//! basic one instead (`lycoris_github`'s `issues` module, "Older servers"). The client does
//! that inside its issue reads, so the scopes and [`IssueListScope::page`] need no retry of
//! their own, and the session's clients share one memory of the refusal
//! ([`lycoris_github::ServerSchemas`]): a host is refused once per run for its rows and once
//! for its details, whichever account asks. The values then simply have no extras
//! ([`IssueList::pinned`] is empty, rows have no type, a detail has no sub-issue, dependency
//! or field lists and no linked branches), like values cached before the extras existed, and
//! the views leave those sections out.
//!
//! # The issue a branch was made for
//!
//! "Create branch" records the issue number in the repository's own configuration,
//! `branch.<name>.lycorisIssue` (git keeps `branch.<name>.*` with the branch on rename and
//! drops it on delete). Reading it is a blocking git call; run it off the UI thread.

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use futures::future::BoxFuture;
use gpui::{App, Entity, Task};
use lycoris_git::{
    CarryChanges, CheckoutOutcome, CheckoutTarget, ConfigScope, FetchRequest, FetchTarget, GitEnv,
    GitError, Interrupt, Oid, Progress, RefError, RemoteRepo, Repository, parse_remote_url,
};
use lycoris_github::{
    ApiError, BodyOf, Client, FilteredQueries, FromBody, IssueDetail, IssuePage, IssueSearch,
    IssueState, IssueStates, IssueSummary, IssueTemplates, IssueUpdate, MAX_TEMPLATE_BYTES,
    MAX_TEMPLATE_FILES, PinnedIssues, RepoPermission, RepoRef, SearchQuery, SortChoice,
    StateCounts, TEMPLATE_DIR, TemplateFile, TimelineItem, WriteRequest,
};
use lycoris_store::{AccountKey, CacheDb, CachedDetail, CachedIssue, StoreError};

use super::cached_repo_id;

use crate::github::pull_list::{PULL_SEARCH_INTERVAL, SEARCH_FRESH_FOR};
use crate::github::scope::{
    FetchContext, GitHubScope, Partial, ProbeRequest, ScopeAnswer, ScopeSync, sync_key_of,
};
use crate::github::task_toggle::{TaskToggle, current_toggle};
use crate::github::writes::{NewWrite, WriteError};

/// How often a shown issue list is probed for changes.
pub const ISSUE_LIST_INTERVAL: Duration = Duration::from_secs(120);

/// How often a shown issue detail is probed for changes, and how long an answer stays fresh
/// on show and focus.
pub const ISSUE_DETAIL_INTERVAL: Duration = Duration::from_secs(60);

/// How many cached rows a list shows before its first fetch: one page.
pub const CACHED_ROWS: usize = 50;

/// The list tabs of the Issues screen, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IssueTab {
    /// Open issues.
    Open,
    /// Open issues assigned to the signed-in user.
    AssignedToMe,
    /// Open issues the signed-in user opened.
    CreatedByMe,
    /// Open issues that mention the signed-in user.
    Mentioned,
    /// Closed issues.
    Closed,
}

impl IssueTab {
    /// Every tab, in display order.
    pub const ALL: [IssueTab; 5] = [
        IssueTab::Open,
        IssueTab::AssignedToMe,
        IssueTab::CreatedByMe,
        IssueTab::Mentioned,
        IssueTab::Closed,
    ];

    /// The tab's label.
    pub fn label(self) -> &'static str {
        match self {
            IssueTab::Open => "Open",
            IssueTab::AssignedToMe => "Assigned to me",
            IssueTab::CreatedByMe => "Created by me",
            IssueTab::Mentioned => "Mentioned",
            IssueTab::Closed => "Closed",
        }
    }

    /// The qualifiers the tab adds to a search.
    fn qualifiers(self) -> &'static str {
        match self {
            IssueTab::Open => "is:open",
            IssueTab::AssignedToMe => "is:open assignee:@me",
            IssueTab::CreatedByMe => "is:open author:@me",
            IssueTab::Mentioned => "is:open mentions:@me",
            IssueTab::Closed => "is:closed",
        }
    }
}

/// What one tab with one filter asks GitHub for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IssueQuery {
    /// The repository's issue list in these states (cached, probe-gated).
    List(IssueStates),
    /// A search inside the repository: a tab that is one (Assigned to me, Created by me,
    /// Mentioned).
    Search(IssueSearch),
    /// The user's filter inside the repository: its first page and, in the same request,
    /// how many issues match it open and closed.
    Filtered {
        /// The rows' search, which later pages follow.
        search: IssueSearch,
        /// The rows' search as text, with the same filter over open and over closed issues.
        queries: FilteredQueries,
    },
}

impl IssueQuery {
    /// The query for `tab` with the user's `filter` text in `repo`. A filter that names its
    /// own state (`is:closed`, `state:open`) replaces the tab's.
    pub fn new(repo: &RepoRef, tab: IssueTab, filter: &str) -> IssueQuery {
        let filter = SearchQuery::parse(filter);
        match (tab, filter.is_empty()) {
            (IssueTab::Open, true) => return IssueQuery::List(IssueStates::Open),
            (IssueTab::Closed, true) => return IssueQuery::List(IssueStates::Closed),
            _ => {}
        }
        let text = filter.to_string();
        let names_state = text.split_whitespace().any(|word| {
            let lower = word.to_ascii_lowercase();
            matches!(
                lower.as_str(),
                "is:open" | "is:closed" | "state:open" | "state:closed"
            )
        });
        // A search with `state`, the tab's own qualifiers (not its state) and `rest`.
        let within_tab = |state: Option<&str>, rest: &str| IssueSearch {
            repo: repo.clone(),
            query: state
                .into_iter()
                .chain(
                    tab.qualifiers()
                        .split_whitespace()
                        .filter(|qualifier| !qualifier.starts_with("is:")),
                )
                .chain(std::iter::once(rest).filter(|rest| !rest.is_empty()))
                .collect::<Vec<_>>()
                .join(" "),
        };
        let tab_state = if tab == IssueTab::Closed {
            "is:closed"
        } else {
            "is:open"
        };
        if filter.is_empty() {
            return IssueQuery::Search(within_tab(Some(tab_state), ""));
        }
        let rows_state = (!names_state).then_some(tab_state);
        let sorted = if filter.sort() == SortChoice::Default {
            format!("{text} sort:updated-desc")
        } else {
            text
        };
        let search = within_tab(rows_state, &sorted);
        // The counts ask about the same filter whatever state it or its tab names.
        let mut stateless = filter;
        stateless.set_state(None);
        let stateless = stateless.to_string();
        let queries = FilteredQueries {
            rows: search.github_query(),
            open: within_tab(Some("is:open"), &stateless).github_query(),
            closed: within_tab(Some("is:closed"), &stateless).github_query(),
        };
        IssueQuery::Filtered { search, queries }
    }
}

/// The qualifiers the filter field completes, with what each does.
pub const QUALIFIERS: &[(&str, &str)] = &[
    ("label:", "Has this label"),
    ("milestone:", "In this milestone"),
    ("assignee:", "Assigned to this person"),
    ("author:", "Opened by this person"),
    ("mentions:", "Mentions this person"),
    ("type:", "Has this issue type"),
    ("is:", "Open or closed"),
    ("reason:", "Why it was closed"),
    ("no:", "Missing a label, assignee or milestone"),
    ("sort:", "Order of the results"),
];

/// A suggestion for the filter field: the text that replaces the word being typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion {
    /// The replacement for the current word (`label:bug `, `sort:updated-desc `).
    pub insert: String,
    /// What the row says beside it.
    pub detail: &'static str,
}

/// Values the filter completes after a qualifier, from what the screen has cached.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompletionValues {
    /// The repository's label names.
    pub labels: Vec<String>,
    /// Open milestone titles.
    pub milestones: Vec<String>,
    /// Logins seen in the list (authors and assignees) and the signed-in user.
    pub people: Vec<String>,
    /// Issue type names seen in the list (`Bug`, `Feature`).
    pub types: Vec<String>,
}

/// Suggestions for the last word of `filter` (the word the cursor ends): qualifier names
/// while typing a bare word, then values after `label:`, `milestone:`, `assignee:`,
/// `author:`, `mentions:`, `type:`, `is:`, `reason:`, `no:` and `sort:`. Values with spaces are
/// quoted, as GitHub's search syntax needs. At most `limit` suggestions.
pub fn complete_qualifier(
    filter: &str,
    values: &CompletionValues,
    limit: usize,
) -> Vec<Completion> {
    let word = if filter.ends_with(char::is_whitespace) {
        ""
    } else {
        filter.split_whitespace().last().unwrap_or("")
    };
    let lower = word.to_ascii_lowercase();
    let Some((qualifier, typed)) = lower.split_once(':') else {
        return QUALIFIERS
            .iter()
            .filter(|(name, _)| name.starts_with(&lower))
            .take(limit)
            .map(|(name, detail)| Completion {
                insert: (*name).to_owned(),
                detail,
            })
            .collect();
    };
    let fixed = |options: &[(&'static str, &'static str)]| -> Vec<(String, &'static str)> {
        options
            .iter()
            .map(|(value, detail)| ((*value).to_owned(), *detail))
            .collect()
    };
    let candidates: Vec<(String, &'static str)> = match qualifier {
        "label" => values.labels.iter().map(|v| (v.clone(), "Label")).collect(),
        "milestone" => values
            .milestones
            .iter()
            .map(|v| (v.clone(), "Milestone"))
            .collect(),
        "assignee" | "author" | "mentions" => std::iter::once(("@me".to_owned(), "You"))
            .chain(values.people.iter().map(|v| (v.clone(), "Person")))
            .collect(),
        "type" => values
            .types
            .iter()
            .map(|v| (v.clone(), "Issue type"))
            .collect(),
        "is" => fixed(&[("open", "Open issues"), ("closed", "Closed issues")]),
        "reason" => fixed(&[
            ("completed", "Closed as completed"),
            ("not-planned", "Closed as not planned"),
            ("duplicate", "Closed as a duplicate"),
        ]),
        "no" => fixed(&[
            ("label", "Without labels"),
            ("assignee", "Without assignees"),
            ("milestone", "Without a milestone"),
        ]),
        "sort" => fixed(&[
            ("updated-desc", "Recently updated"),
            ("created-desc", "Newest"),
            ("created-asc", "Oldest"),
            ("comments-desc", "Most commented"),
        ]),
        _ => Vec::new(),
    };
    let typed = typed.trim_matches('"');
    let original_qualifier = word.split_once(':').map_or(qualifier, |(name, _)| name);
    candidates
        .into_iter()
        .filter(|(value, _)| value.to_lowercase().starts_with(typed))
        .take(limit)
        .map(|(value, detail)| {
            let value = if value.contains(char::is_whitespace) {
                format!("\"{value}\"")
            } else {
                value
            };
            Completion {
                insert: format!("{original_qualifier}:{value} "),
                detail,
            }
        })
        .collect()
}

/// `filter` with its last word replaced by `completion` (or the completion appended after a
/// trailing space).
pub fn apply_completion(filter: &str, completion: &Completion) -> String {
    if filter.is_empty() || filter.ends_with(char::is_whitespace) {
        return format!("{filter}{}", completion.insert);
    }
    let start = filter
        .rfind(char::is_whitespace)
        .map_or(0, |index| index + 1);
    format!("{}{}", filter.get(..start).unwrap_or(""), completion.insert)
}

/// The longest slug part of a proposed branch name, in bytes.
pub const MAX_SLUG: usize = 48;

/// The branch name "Create branch" proposes for issue `number`: `<number>-<slug>`, the title
/// lower-cased with every run of characters other than ASCII letters and digits turned into
/// one `-`, cut at a word boundary to [`MAX_SLUG`] bytes (`231-fetch-scheduler-stalls`).
/// A title with nothing usable gives `<number>-issue`. The result is always a valid branch
/// name; the user can edit it.
pub fn branch_name_for_issue(number: u64, title: &str) -> String {
    let mut slug = String::new();
    for c in title.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let mut slug = slug.trim_end_matches('-').to_owned();
    if slug.len() > MAX_SLUG {
        let cut = slug
            .get(..=MAX_SLUG)
            .and_then(|head| head.rfind('-'))
            .filter(|cut| *cut > 0)
            .unwrap_or(MAX_SLUG);
        slug.truncate(cut);
        slug = slug.trim_end_matches('-').to_owned();
    }
    if slug.is_empty() {
        format!("{number}-issue")
    } else {
        format!("{number}-{slug}")
    }
}

/// The configuration key that records the issue `branch` was created for.
pub fn issue_link_key(branch: &str) -> String {
    format!("branch.{branch}.lycorisIssue")
}

/// The issue number recorded for `branch` by "Create branch", if any. Blocks (git config).
pub fn issue_for_branch(repo: &Repository, branch: &str) -> Result<Option<u64>, GitError> {
    Ok(repo
        .config_get(&issue_link_key(branch), ConfigScope::Local)?
        .and_then(|value| value.trim().parse().ok()))
}

/// Records that `branch` was created for issue `number`. Blocks (git config).
pub fn link_branch_to_issue(repo: &Repository, branch: &str, number: u64) -> Result<(), GitError> {
    repo.config_set(
        &issue_link_key(branch),
        Some(&number.to_string()),
        ConfigScope::Local,
    )
}

/// The commit "Create branch for this issue" starts from: the default branch as last fetched
/// from a remote that points at `hosted` (`refs/remotes/<remote>/<default_branch>`), else the
/// local branch of that name. `None` when neither exists (never fetched, or an empty
/// repository). Blocks.
pub fn issue_branch_start(
    repo: &Repository,
    hosted: &RemoteRepo,
    default_branch: &str,
) -> Result<Option<Oid>, GitError> {
    let same = |url: &[u8]| {
        parse_remote_url(url.into()).is_some_and(|found| {
            found.host == hosted.host
                && found.owner.eq_ignore_ascii_case(&hosted.owner)
                && found.name.eq_ignore_ascii_case(&hosted.name)
        })
    };
    for remote in repo.remotes()? {
        if same(&remote.fetch_url) || same(&remote.push_url) {
            let spec = format!("refs/remotes/{}/{default_branch}", remote.name);
            if let Some(oid) = repo.resolve_commit(&spec)? {
                return Ok(Some(oid));
            }
        }
    }
    repo.resolve_commit(&format!("refs/heads/{default_branch}"))
}

/// "Create branch for this issue": creates `name` at [`issue_branch_start`],
/// remembers that it is for issue `number` ([`link_branch_to_issue`]) and switches to it,
/// carrying local changes. The branch stays (linked) when the switch is refused because
/// local changes are in the way; the outcome says so. Blocks.
///
/// # Errors
///
/// [`RefError::NotFound`] naming the default branch when there is no commit to start from,
/// [`RefError::InvalidName`] or [`RefError::Exists`] for the name, and git's own failures.
pub fn create_issue_branch(
    repo: &Repository,
    hosted: &RemoteRepo,
    default_branch: &str,
    name: &str,
    number: u64,
) -> Result<CheckoutOutcome, RefError> {
    let start =
        issue_branch_start(repo, hosted, default_branch)?.ok_or_else(|| RefError::NotFound {
            name: default_branch.to_owned(),
        })?;
    repo.create_branch(name, Some(start))?;
    link_branch_to_issue(repo, name, number)?;
    Ok(repo.checkout(&CheckoutTarget::Branch(name.into()), CarryChanges::Carry)?)
}

/// The first remote that points at `hosted` (by fetch or push URL). Blocks.
fn hosted_remote(repo: &Repository, hosted: &RemoteRepo) -> Result<Option<String>, GitError> {
    let same = |url: &[u8]| {
        parse_remote_url(url.into()).is_some_and(|found| {
            found.host == hosted.host
                && found.owner.eq_ignore_ascii_case(&hosted.owner)
                && found.name.eq_ignore_ascii_case(&hosted.name)
        })
    };
    Ok(repo
        .remotes()?
        .into_iter()
        .find(|remote| same(&remote.fetch_url) || same(&remote.push_url))
        .map(|remote| remote.name.to_string()))
}

/// The second half of "Create branch for this issue" when GitHub made the branch and linked
/// it to the issue (`createLinkedBranch`): fetches the remote that points at `hosted`,
/// creates `name` at `<remote>/<name>` tracking it, remembers that it is for issue `number`
/// ([`link_branch_to_issue`]) and switches to it, carrying local changes. Blocks on the
/// network.
///
/// # Errors
///
/// [`RefError::NotFound`] when no remote points at `hosted` or the fetch didn't bring
/// `<remote>/<name>`, [`RefError::Exists`] for a local branch of that name, and git's own
/// failures (the fetch's included).
pub fn check_out_linked_branch(
    repo: &Repository,
    hosted: &RemoteRepo,
    name: &str,
    number: u64,
    net: &GitEnv,
    progress: impl FnMut(Progress),
    interrupt: &Interrupt,
) -> Result<CheckoutOutcome, RefError> {
    let remote = hosted_remote(repo, hosted)?.ok_or_else(|| RefError::NotFound {
        name: format!("a remote for {}/{}", hosted.owner, hosted.name),
    })?;
    let request = FetchRequest {
        target: FetchTarget::Remote(remote.clone()),
        prune: false,
    };
    repo.fetch(&request, net, progress, interrupt)?;
    let upstream = format!("{remote}/{name}");
    let start = repo
        .resolve_commit(&format!("refs/remotes/{upstream}"))?
        .ok_or_else(|| RefError::NotFound {
            name: upstream.clone(),
        })?;
    repo.create_branch(name, Some(start))?;
    repo.set_upstream(name, Some(&upstream))?;
    link_branch_to_issue(repo, name, number)?;
    Ok(repo.checkout(&CheckoutTarget::Branch(name.into()), CarryChanges::Carry)?)
}

/// The line a pull request body gets for a branch made for issue `number`, which closes the
/// issue when the pull request merges.
pub fn closing_reference(number: u64) -> String {
    format!("Closes #{number}")
}

/// What an issue list shows: the first page of a tab and filter, plus what the repository
/// allows. Later pages are read on demand by the screen ([`Client::issue_list`] and
/// [`Client::issue_search`] with [`IssueList::next`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueList {
    /// The issues, in the query's order.
    pub issues: Vec<IssueSummary>,
    /// How many match in all (`None` while only the cache was read).
    pub total: Option<u64>,
    /// The cursor of the second page.
    pub next: Option<String>,
    /// How many issues match the filter open and closed; `None` for a list without a filter
    /// (its tabs' own totals say) and for a filter cached before counts were read.
    pub counts: Option<StateCounts>,
    /// Whether the repository has issues turned on (assumed until GitHub says otherwise).
    pub has_issues_enabled: bool,
    /// The signed-in user's permission (`None` until a list read reports it).
    pub permission: RepoPermission,
    /// The repository's pinned issues, read with the plain lists' first page and
    /// cached with it; always empty for a search.
    pub pinned: Vec<IssueSummary>,
    /// The raw JSON of each fetched row, parallel to `issues`, for the cache (empty for a
    /// value read from the cache).
    rows: Arc<[String]>,
    /// The raw JSON of each fetched pinned row, parallel to `pinned` (empty for a value read
    /// from the cache).
    pinned_rows: Arc<[String]>,
}

impl IssueList {
    fn from_page(page: IssuePage) -> IssueList {
        IssueList {
            issues: page.issues,
            total: Some(page.total),
            next: page.next,
            counts: None,
            has_issues_enabled: page.has_issues_enabled,
            permission: page.permission,
            pinned: Vec::new(),
            rows: page.rows.into(),
            pinned_rows: Arc::from([]),
        }
    }

    fn with_pinned(self, pinned: PinnedIssues) -> IssueList {
        IssueList {
            pinned: pinned.issues,
            pinned_rows: pinned.rows.into(),
            ..self
        }
    }

    /// Applies an issue's new state to its row (an optimistic close or reopen). Idempotent.
    pub fn set_state(&mut self, number: u64, state: IssueState) {
        for issue in &mut self.issues {
            if issue.number == number {
                issue.state = state;
            }
        }
    }
}

/// The first page of one tab and filter of a repository's issues
/// ([`ScopeSync`](crate::ScopeSync) scope). The plain Open and Closed tabs read the issue list
/// behind the REST probe and cache rows in the `issues` table; searches have no probe and cache
/// their page as a detail body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueListScope {
    /// The host (`github.com`).
    pub host: String,
    /// The repository.
    pub repo: RepoRef,
    /// The tab and filter, as a request.
    pub query: IssueQuery,
}

impl IssueListScope {
    /// The scope of `tab` with `filter` in `repo` on `host`.
    pub fn new(host: impl Into<String>, repo: RepoRef, tab: IssueTab, filter: &str) -> Self {
        let query = IssueQuery::new(&repo, tab, filter);
        IssueListScope {
            host: host.into(),
            repo,
            query,
        }
    }

    /// The sync key ([`ScopeSync::sync_key`](crate::ScopeSync::sync_key)) of the open issues of
    /// `repo` on `host`, for a write that changes them or the pinned ones read with them.
    pub fn open_issues_key(host: &str, repo: RepoRef) -> String {
        sync_key_of(&IssueListScope::new(host, repo, IssueTab::Open, ""))
    }

    /// Reads the page after `cursor` (a list's `next`) with `client`: the screen reads later
    /// pages itself as the list scrolls to its end; only the first page is cached.
    pub fn page(
        &self,
        client: Client,
        cursor: String,
    ) -> BoxFuture<'static, Result<IssuePage, ApiError>> {
        let scope = self.clone();
        Box::pin(async move {
            match &scope.query {
                IssueQuery::List(states) => {
                    client.issue_list(&scope.repo, *states, Some(&cursor)).await
                }
                IssueQuery::Search(search) | IssueQuery::Filtered { search, .. } => {
                    client.issue_search(search, Some(&cursor)).await
                }
            }
        })
    }
}

/// The cached body of a search page: its rows and total.
#[derive(serde::Serialize, serde::Deserialize)]
struct CachedSearch {
    total: u64,
    rows: Vec<String>,
    /// The filter's open and closed counts; absent for a tab's search and in bodies cached
    /// before counts were read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    counts: Option<StateCounts>,
}

/// The `state` words ([`state_words`]) of the cached rows a list shows.
fn cached_states(states: IssueStates) -> &'static [&'static str] {
    match states {
        IssueStates::Open => &["open"],
        IssueStates::Closed => &["closed"],
        IssueStates::All => &["open", "closed"],
    }
}

/// The cache's `state` and `state_reason` words for an issue state.
fn state_words(state: IssueState) -> (&'static str, Option<&'static str>) {
    use lycoris_github::CloseReason;
    match state {
        IssueState::Open => ("open", None),
        IssueState::Closed(reason) => (
            "closed",
            match reason {
                Some(CloseReason::Completed) => Some("completed"),
                Some(CloseReason::NotPlanned) => Some("not_planned"),
                Some(CloseReason::Duplicate) => Some("duplicate"),
                _ => None,
            },
        ),
    }
}

impl IssueListScope {
    /// The detail cache's key for the plain lists' pinned issues, shared by the Open and
    /// Closed lists of one repository.
    fn pinned_key(&self) -> String {
        format!(
            "repos/{}/{}/issues#pinned@{}",
            self.repo.owner, self.repo.name, self.host
        )
    }
}

impl GitHubScope for IssueListScope {
    type Value = IssueList;

    fn host(&self) -> &str {
        &self.host
    }

    fn key(&self) -> String {
        let base = format!("repos/{}/{}/issues", self.repo.owner, self.repo.name);
        match &self.query {
            IssueQuery::List(IssueStates::Open) => format!("{base}#open"),
            IssueQuery::List(IssueStates::Closed) => format!("{base}#closed"),
            IssueQuery::List(IssueStates::All) => format!("{base}#all"),
            IssueQuery::Search(search) | IssueQuery::Filtered { search, .. } => {
                format!("{base}?q={}", search.github_query())
            }
        }
    }

    fn read_cache(&self, cache: &CacheDb) -> Result<Option<IssueList>, StoreError> {
        let mut counts = None;
        let mut pinned = Vec::new();
        let rows: Vec<String> = match &self.query {
            IssueQuery::List(states) => {
                let Some(repo) = cache.repo_id(&self.host, &self.repo.owner, &self.repo.name)?
                else {
                    return Ok(None);
                };
                if let Some(body) = cache.detail(&self.pinned_key())?
                    && let Ok(rows) = serde_json::from_slice::<Vec<String>>(&body.body)
                {
                    pinned = rows
                        .iter()
                        .filter_map(|row| IssueSummary::from_row_json(row).ok())
                        .collect();
                }
                cache
                    .newest_issues(repo, cached_states(*states), CACHED_ROWS)?
                    .into_iter()
                    .map(|issue| issue.list_json)
                    .collect()
            }
            IssueQuery::Search(_) | IssueQuery::Filtered { .. } => {
                let Some(detail) = cache.detail(&self.key())? else {
                    return Ok(None);
                };
                match serde_json::from_slice::<CachedSearch>(&detail.body) {
                    Ok(search) => {
                        counts = search.counts;
                        search.rows
                    }
                    Err(_) => return Ok(None),
                }
            }
        };
        if rows.is_empty() {
            return Ok(None);
        }
        // A row this version cannot read is left out rather than failing the whole list.
        let issues = rows
            .iter()
            .filter_map(|row| IssueSummary::from_row_json(row).ok())
            .collect();
        Ok(Some(IssueList {
            issues,
            total: None,
            next: None,
            counts,
            has_issues_enabled: true,
            permission: RepoPermission::None,
            pinned,
            rows: Arc::from([]),
            pinned_rows: Arc::from([]),
        }))
    }

    fn write_cache(&self, cache: &CacheDb, value: &IssueList) -> Result<(), StoreError> {
        if value.rows.len() != value.issues.len() {
            // Only fetched values carry their rows; an edited cache value is not written.
            return Ok(());
        }
        match &self.query {
            IssueQuery::List(states) => {
                let repo = cached_repo_id(cache, &self.host, &self.repo.owner, &self.repo.name)?;
                let rows: Vec<CachedIssue> = value
                    .issues
                    .iter()
                    .zip(value.rows.iter())
                    .map(|(issue, json)| {
                        let (state, reason) = state_words(issue.state);
                        CachedIssue {
                            repo,
                            number: u32::try_from(issue.number).unwrap_or(u32::MAX),
                            node_id: None,
                            state: state.to_owned(),
                            state_reason: reason.map(str::to_owned),
                            title: issue.title.clone(),
                            author: issue.author.as_ref().map(|author| author.login.clone()),
                            updated_at: issue.updated_at,
                            list_json: json.clone(),
                        }
                    })
                    .collect();
                cache.upsert_issues(&rows)?;
                // Rows this page no longer lists left the tab (closed or reopened): drop them,
                // or the cache would draw them in the wrong tab after a restart, and the
                // probe's 304 would keep them there.
                let states = cached_states(*states);
                let kept: Vec<u32> = rows.iter().map(|row| row.number).collect();
                let oldest = rows.iter().map(|row| row.updated_at).min();
                let since = match (&value.next, oldest) {
                    (None, _) => None,
                    (Some(_), Some(oldest)) => Some(oldest),
                    // More pages but none of them read: nothing to compare against.
                    (Some(_), None) => return Ok(()),
                };
                cache.prune_issues(repo, states, &kept, since)?;
                if value.pinned_rows.len() == value.pinned.len() {
                    let now = Utc::now();
                    cache.put_detail(&CachedDetail {
                        scope: self.pinned_key(),
                        host: self.host.clone(),
                        closed: false,
                        updated_at: now,
                        synced_at: now,
                        body: serde_json::to_vec(&*value.pinned_rows).unwrap_or_default(),
                    })?;
                }
                Ok(())
            }
            IssueQuery::Search(_) | IssueQuery::Filtered { .. } => {
                let body = serde_json::to_vec(&CachedSearch {
                    total: value.total.unwrap_or(0),
                    rows: value.rows.to_vec(),
                    counts: value.counts,
                })
                .unwrap_or_default();
                let now = Utc::now();
                cache.put_detail(&CachedDetail {
                    scope: self.key(),
                    host: self.host.clone(),
                    // One row for every search ever typed: it ages out once not searched for
                    // long.
                    closed: true,
                    updated_at: now,
                    synced_at: now,
                    body,
                })
            }
        }
    }

    fn probe(&self) -> Option<ProbeRequest> {
        matches!(self.query, IssueQuery::List(_)).then(|| {
            ProbeRequest::new(
                &["repos", &self.repo.owner, &self.repo.name, "issues"],
                &[
                    ("state", "all"),
                    ("sort", "updated"),
                    ("direction", "desc"),
                    ("per_page", "1"),
                ],
            )
        })
    }

    fn fetch(
        &self,
        client: Client,
        _context: FetchContext,
    ) -> BoxFuture<'static, Result<ScopeAnswer<IssueList>, ApiError>> {
        let scope = self.clone();
        Box::pin(async move {
            let (page, counts) = match &scope.query {
                IssueQuery::List(states) => {
                    // Pinned issues come in the same query: no request of their own.
                    let (page, pinned) =
                        client.issue_list_with_pinned(&scope.repo, *states).await?;
                    return Ok(ScopeAnswer::fresh(
                        IssueList::from_page(page).with_pinned(pinned),
                    ));
                }
                IssueQuery::Search(search) => (client.issue_search(search, None).await?, None),
                IssueQuery::Filtered { queries, .. } => {
                    let (page, counts) = client.filtered_issues(queries).await?;
                    (page, Some(counts))
                }
            };
            Ok(ScopeAnswer::fresh(IssueList {
                counts,
                ..IssueList::from_page(page)
            }))
        })
    }

    fn next_poll(&self, _value: Option<&IssueList>) -> Option<Duration> {
        Some(match self.query {
            IssueQuery::Filtered { .. } => PULL_SEARCH_INTERVAL,
            IssueQuery::List(_) | IssueQuery::Search(_) => ISSUE_LIST_INTERVAL,
        })
    }

    fn fresh_for(&self) -> Duration {
        match self.query {
            IssueQuery::Filtered { .. } => SEARCH_FRESH_FOR,
            IssueQuery::List(_) | IssueQuery::Search(_) => Duration::ZERO,
        }
    }
}

/// One issue with its conversation ([`ScopeSync`](crate::ScopeSync) scope), cached as one
/// detail body. Revalidated on open, on focus and every [`ISSUE_DETAIL_INTERVAL`] while shown,
/// behind a conditional REST probe of `GET /repos/{owner}/{repo}/issues/{number}`: the
/// issue's ETag changes with its `updated_at` (comments, labels, state), so an unchanged
/// issue costs a free 304 instead of a GraphQL query. Keyed by repository and number, so it
/// works for repositories that are not added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueDetailScope {
    /// The host (`github.com`).
    pub host: String,
    /// The repository.
    pub repo: RepoRef,
    /// The issue number.
    pub number: u64,
}

/// What an issue detail scope shows: the decoded detail and the body it came from (for the
/// cache).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueDetailValue {
    /// The issue.
    pub detail: IssueDetail,
    /// The response `data` the detail was decoded from.
    body: Arc<[u8]>,
    /// Whether it was read with every field asked for today. One kept by an older version may
    /// lack some, and an unchanged issue does not bring them.
    complete: bool,
}

/// The newest field both documents of the detail ask for: a kept body without it was read by
/// an older version. Raise it when a field is added.
const NEWEST_FIELD: &[u8] = b"\"viewerCanSubscribe\"";

impl IssueDetailScope {
    /// The detail cache's scope key: `issue:<host>/<owner>/<name>#<number>`.
    fn cache_key(&self) -> String {
        format!(
            "issue:{}/{}/{}#{}",
            self.host, self.repo.owner, self.repo.name, self.number
        )
    }
}

impl GitHubScope for IssueDetailScope {
    type Value = IssueDetailValue;

    fn host(&self) -> &str {
        &self.host
    }

    fn key(&self) -> String {
        format!(
            "repos/{}/{}/issues/{}",
            self.repo.owner, self.repo.name, self.number
        )
    }

    fn read_cache(&self, cache: &CacheDb) -> Result<Option<IssueDetailValue>, StoreError> {
        let Some(cached) = cache.detail(&self.cache_key())? else {
            return Ok(None);
        };
        // A body this version cannot read is as good as no cache.
        Ok(IssueDetail::from_body(&cached.body)
            .ok()
            .map(|detail| IssueDetailValue {
                detail,
                complete: cached
                    .body
                    .windows(NEWEST_FIELD.len())
                    .any(|bytes| bytes == NEWEST_FIELD),
                body: cached.body.into(),
            }))
    }

    fn write_cache(&self, cache: &CacheDb, value: &IssueDetailValue) -> Result<(), StoreError> {
        cache.put_detail(&CachedDetail {
            scope: self.cache_key(),
            host: self.host.clone(),
            closed: !value.detail.summary.state.is_open(),
            updated_at: value.detail.summary.updated_at,
            synced_at: Utc::now(),
            body: value.body.to_vec(),
        })
    }

    fn probe(&self) -> Option<ProbeRequest> {
        let number = self.number.to_string();
        Some(ProbeRequest::new(
            &[
                "repos",
                &self.repo.owner,
                &self.repo.name,
                "issues",
                &number,
            ],
            &[],
        ))
    }

    fn probe_covers(&self, value: &IssueDetailValue) -> bool {
        value.complete
    }

    fn fetch(
        &self,
        client: Client,
        context: FetchContext,
    ) -> BoxFuture<'static, Result<ScopeAnswer<IssueDetailValue>, ApiError>> {
        self.fetch_progressive(client, context, Partial::discard())
    }

    /// The issue, handing `partial` the issue with its first timeline page while later pages
    /// load (`Client::issue_detail_progressive`). A partial value has no cache body.
    fn fetch_progressive(
        &self,
        client: Client,
        _context: FetchContext,
        partial: Partial<IssueDetailValue>,
    ) -> BoxFuture<'static, Result<ScopeAnswer<IssueDetailValue>, ApiError>> {
        let scope = self.clone();
        Box::pin(async move {
            let shown = |detail| {
                partial.send(IssueDetailValue {
                    detail,
                    body: Arc::from(&[][..]),
                    complete: true,
                });
            };
            let (detail, raw) = client
                .issue_detail_progressive(&scope.repo, scope.number, shown)
                .await?;
            let body = serde_json::to_vec(&raw).unwrap_or_default();
            Ok(ScopeAnswer::fresh(IssueDetailValue {
                detail,
                body: body.into(),
                complete: true,
            }))
        })
    }

    fn next_poll(&self, _value: Option<&IssueDetailValue>) -> Option<Duration> {
        Some(ISSUE_DETAIL_INTERVAL)
    }

    fn fresh_for(&self) -> Duration {
        ISSUE_DETAIL_INTERVAL
    }
}

/// Flips a task-list checkbox in the description or a comment of `sync`'s issue: reads the
/// body GitHub has now with `client`, makes the same one-character change there
/// (`TaskToggle::reapply`) and submits it by `account` (`PATCH` of the issue or the comment),
/// shown at once. The task ends with GitHub's answer; when the checkbox's line changed on
/// GitHub it ends with [`WriteError::Changed`] without sending anything, and the issue is
/// read again so the current text shows.
pub fn toggle_issue_task(
    sync: &Entity<ScopeSync<IssueDetailScope>>,
    client: Client,
    account: AccountKey,
    toggle: TaskToggle,
    cx: &mut App,
) -> Task<Result<(), WriteError>> {
    let scope = sync.read(cx).scope().clone();
    let sync = sync.downgrade();
    cx.spawn(async move |cx| {
        let body = match current_toggle(&client, &scope.repo, &toggle).await {
            Ok(body) => body,
            Err(error) => {
                if error == WriteError::Changed {
                    let _ = sync.update(cx, ScopeSync::refresh);
                }
                return Err(error);
            }
        };
        let number = scope.number;
        let (label, request) = match toggle.of {
            BodyOf::Issue(_) => {
                let update = IssueUpdate {
                    body: Some(body.clone()),
                    ..IssueUpdate::default()
                };
                (format!("Edit #{number}"), update.write(&scope.repo, number))
            }
            BodyOf::Comment(id) => (
                format!("Edit a comment on #{number}"),
                WriteRequest::edit_comment(&scope.repo, id, &body),
            ),
        };
        let of = toggle.of;
        let sent = sync.update(cx, |sync, cx| {
            sync.write(
                NewWrite::new(account, label, request),
                move |value: &mut IssueDetailValue| set_body(&mut value.detail, of, &body),
                cx,
            )
        });
        match sent {
            Ok(task) => task.await.map(drop),
            Err(_) => Ok(()),
        }
    })
}

/// Shows `body` as the new text of `of` in `detail` (idempotent).
fn set_body(detail: &mut IssueDetail, of: BodyOf, body: &str) {
    match of {
        BodyOf::Issue(_) => {
            body.clone_into(&mut detail.body);
            detail.edited = true;
        }
        BodyOf::Comment(id) => {
            for item in &mut detail.timeline {
                if let TimelineItem::Comment(comment) = item
                    && comment.database_id == Some(id)
                {
                    body.clone_into(&mut comment.body);
                    comment.edited = true;
                }
            }
        }
    }
}

/// The issue templates of `repo`. GitHub's contents API is the truth (it reads the default
/// branch, as GitHub's own chooser does); the local clone's working tree stands in when there
/// is no client or the request fails for want of a connection, so creating an issue offline
/// still offers the templates. Blocking file reads; run it on the background executor.
///
/// # Errors
///
/// The request's error when GitHub refused it, or when it failed and there is no clone.
pub async fn load_issue_templates(
    local: Option<Arc<Repository>>,
    client: Option<Client>,
    repo: RepoRef,
) -> Result<IssueTemplates, ApiError> {
    let from_clone = |local: &Repository| IssueTemplates::parse(local_template_files(local));
    let Some(client) = client else {
        return Ok(local.as_deref().map_or_default(from_clone));
    };
    match client.issue_template_files(&repo).await {
        Ok(files) => Ok(IssueTemplates::parse(files)),
        Err(ApiError::Transport(error)) => match local.as_deref() {
            Some(local) => Ok(from_clone(local)),
            None => Err(ApiError::Transport(error)),
        },
        Err(error) => Err(error),
    }
}

/// The template folder's files in the working tree, by name, skipping folders, unreadable
/// files and files over [`MAX_TEMPLATE_BYTES`].
fn local_template_files(repo: &Repository) -> Vec<TemplateFile> {
    let dir = repo.work_dir().join(TEMPLATE_DIR);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut files: Vec<TemplateFile> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let metadata = entry.metadata().ok()?;
            if !metadata.is_file() || metadata.len() > MAX_TEMPLATE_BYTES {
                return None;
            }
            let filename = entry.file_name().into_string().ok()?;
            let bytes = std::fs::read(entry.path()).ok()?;
            Some(TemplateFile {
                filename,
                text: String::from_utf8_lossy(&bytes).into_owned(),
            })
        })
        .collect();
    files.sort_by(|a, b| a.filename.cmp(&b.filename));
    files.truncate(MAX_TEMPLATE_FILES);
    files
}

#[cfg(test)]
mod tests {
    use lycoris_git::{CheckoutOutcome, RefError, RemoteRepo, Repository};
    use lycoris_github::{IssueSearch, IssueStates, RepoRef};
    use lycoris_testkit::TestRepo;

    use super::{
        Completion, CompletionValues, IssueQuery, IssueTab, MAX_SLUG, apply_completion,
        branch_name_for_issue, check_out_linked_branch, complete_qualifier, create_issue_branch,
        issue_for_branch,
    };

    fn repo() -> RepoRef {
        RepoRef::new("octo", "app")
    }

    fn search(query: &str) -> IssueQuery {
        IssueQuery::Search(IssueSearch {
            repo: repo(),
            query: query.to_owned(),
        })
    }

    #[test]
    fn plain_open_and_closed_tabs_use_the_list_everything_else_searches() {
        assert_eq!(
            IssueQuery::new(&repo(), IssueTab::Open, "  "),
            IssueQuery::List(IssueStates::Open)
        );
        assert_eq!(
            IssueQuery::new(&repo(), IssueTab::Closed, ""),
            IssueQuery::List(IssueStates::Closed)
        );
        assert_eq!(
            IssueQuery::new(&repo(), IssueTab::AssignedToMe, ""),
            search("is:open assignee:@me")
        );
    }

    /// The rows, open-count and closed-count searches of a filter, as GitHub receives them.
    fn filtered(tab: IssueTab, filter: &str) -> [String; 3] {
        match IssueQuery::new(&repo(), tab, filter) {
            IssueQuery::Filtered { search, queries } => {
                assert_eq!(
                    queries.rows,
                    search.github_query(),
                    "later pages follow the rows"
                );
                [queries.rows, queries.open, queries.closed]
            }
            other => panic!("{filter:?} is no filter: {other:?}"),
        }
    }

    #[test]
    fn a_filter_asks_its_rows_by_update_and_its_counts_over_both_states() {
        assert_eq!(
            filtered(IssueTab::Open, "label:bug   crash"),
            [
                "repo:octo/app is:issue is:open label:bug crash sort:updated-desc",
                "repo:octo/app is:issue is:open label:bug crash",
                "repo:octo/app is:issue is:closed label:bug crash",
            ]
        );
        assert_eq!(
            filtered(IssueTab::Mentioned, "is:closed sort:created-asc"),
            [
                "repo:octo/app is:issue mentions:@me is:closed sort:created-asc",
                "repo:octo/app is:issue is:open mentions:@me sort:created-asc",
                "repo:octo/app is:issue is:closed mentions:@me sort:created-asc",
            ],
            "the filter's state wins over the tab's for the rows, and its own sort stays"
        );
        assert_eq!(
            filtered(IssueTab::Closed, "label:\"good first issue\"")[0],
            "repo:octo/app is:issue is:closed label:\"good first issue\" sort:updated-desc"
        );
    }

    #[test]
    fn two_spellings_of_a_filter_are_one_scope() {
        use crate::github::scope::GitHubScope as _;

        let scope =
            |filter: &str| super::IssueListScope::new("github.com", repo(), IssueTab::Open, filter);
        assert_eq!(
            scope("label:bug author:ada"),
            scope(" label:bug \t author:ada  ")
        );
        assert_eq!(
            scope("label:bug author:ada").key(),
            scope(" label:bug \t author:ada  ").key()
        );
    }

    #[test]
    fn bare_words_complete_qualifier_names() {
        let values = CompletionValues::default();
        let names: Vec<String> = complete_qualifier("crash m", &values, 10)
            .into_iter()
            .map(|completion| completion.insert)
            .collect();
        assert_eq!(names, ["milestone:", "mentions:"]);
        assert_eq!(complete_qualifier("crash ", &values, 3).len(), 3);
    }

    #[test]
    fn qualifier_values_complete_and_quote_spaces() {
        let values = CompletionValues {
            labels: vec!["bug".to_owned(), "good first issue".to_owned()],
            milestones: Vec::new(),
            people: vec!["mona".to_owned()],
            types: vec!["Bug".to_owned(), "Feature request".to_owned()],
        };
        let inserts = |filter: &str| -> Vec<String> {
            complete_qualifier(filter, &values, 10)
                .into_iter()
                .map(|completion| completion.insert)
                .collect()
        };
        assert_eq!(inserts("label:g"), ["label:\"good first issue\" "]);
        assert_eq!(inserts("Label:B"), ["Label:bug "]);
        assert_eq!(inserts("author:"), ["author:@me ", "author:mona "]);
        assert_eq!(inserts("type:"), ["type:Bug ", "type:\"Feature request\" "]);
        assert_eq!(inserts("type:b"), ["type:Bug "]);
        assert_eq!(
            inserts("sort:c"),
            [
                "sort:created-desc ",
                "sort:created-asc ",
                "sort:comments-desc "
            ]
        );
        assert_eq!(inserts("unknown:x"), Vec::<String>::new());
    }

    #[test]
    fn completions_replace_only_the_last_word() {
        let completion = Completion {
            insert: "label:bug ".to_owned(),
            detail: "Label",
        };
        assert_eq!(
            apply_completion("crash lab", &completion),
            "crash label:bug "
        );
        assert_eq!(apply_completion("crash ", &completion), "crash label:bug ");
        assert_eq!(apply_completion("", &completion), "label:bug ");
    }

    #[test]
    fn branch_names_are_number_and_slug() {
        assert_eq!(
            branch_name_for_issue(231, "Fetch scheduler stalls after sleep!"),
            "231-fetch-scheduler-stalls-after-sleep"
        );
        assert_eq!(
            branch_name_for_issue(7, "  [Bug]: crash -- on   Ünïcode/paths "),
            "7-bug-crash-on-n-code-paths"
        );
        assert_eq!(branch_name_for_issue(9, "🚀✨"), "9-issue");
        let long = branch_name_for_issue(
            12,
            "a very long title that keeps going well past the limit of what a branch should be",
        );
        let slug = long.strip_prefix("12-").unwrap();
        assert!(slug.len() <= MAX_SLUG, "{long}");
        assert!(!slug.ends_with('-'), "{long}");
        assert_eq!(slug, "a-very-long-title-that-keeps-going-well-past-the");
    }

    fn hello() -> RemoteRepo {
        RemoteRepo {
            host: "github.com".to_owned(),
            owner: "octo-org".to_owned(),
            name: "hello-world".to_owned(),
        }
    }

    /// A clone whose `origin` names the hosted repository, with the default branch fetched
    /// one commit ahead of the local `main` and the working tree on another branch.
    fn clone_on_topic() -> (TestRepo, TestRepo) {
        let origin = TestRepo::script("write a.txt one\n commit one");
        let clone = TestRepo::clone_of(&origin);
        origin.run("write a.txt two\n commit two");
        clone.git(&["fetch", "-q", "origin"]);
        clone.git(&["switch", "-q", "-c", "topic"]);
        clone.git(&[
            "remote",
            "set-url",
            "origin",
            "https://github.com/Octo-Org/hello-world.git",
        ]);
        (origin, clone)
    }

    #[test]
    fn an_issue_branch_starts_at_the_fetched_default_branch_and_is_linked() {
        let (origin, clone) = clone_on_topic();
        let repo = Repository::discover(clone.path()).unwrap();
        let outcome = create_issue_branch(&repo, &hello(), "main", "231-crash-on-start", 231);
        assert!(
            matches!(outcome, Ok(CheckoutOutcome::Switched)),
            "{outcome:?}"
        );
        // The git oracle: the branch is checked out at the remote's tip, not the local main.
        assert_eq!(
            clone.git(&["branch", "--show-current"]).trim(),
            "231-crash-on-start"
        );
        assert_eq!(clone.rev_parse("HEAD"), origin.rev_parse("main"));
        assert_ne!(clone.rev_parse("HEAD"), clone.rev_parse("main"));
        assert_eq!(
            clone
                .git(&["config", "branch.231-crash-on-start.lycorisIssue"])
                .trim(),
            "231"
        );
        assert_eq!(
            issue_for_branch(&repo, "231-crash-on-start").unwrap(),
            Some(231)
        );
    }

    #[test]
    fn an_issue_branch_falls_back_to_the_local_default_branch_and_refuses_bad_names() {
        let (_origin, clone) = clone_on_topic();
        clone.git(&["remote", "remove", "origin"]);
        let repo = Repository::discover(clone.path()).unwrap();
        let outcome = create_issue_branch(&repo, &hello(), "main", "7-x", 7);
        assert!(outcome.is_ok(), "{outcome:?}");
        assert_eq!(clone.rev_parse("HEAD"), clone.rev_parse("main"));

        let taken = create_issue_branch(&repo, &hello(), "main", "7-x", 7);
        assert!(matches!(taken, Err(RefError::Exists { .. })), "{taken:?}");
        let invalid = create_issue_branch(&repo, &hello(), "main", "bad..name", 7);
        assert!(
            matches!(invalid, Err(RefError::InvalidName { .. })),
            "{invalid:?}"
        );
        let nowhere = create_issue_branch(&repo, &hello(), "trunk", "7-y", 7);
        assert!(
            matches!(&nowhere, Err(RefError::NotFound { name }) if name == "trunk"),
            "{nowhere:?}"
        );
        assert_eq!(issue_for_branch(&repo, "7-y").unwrap(), None);
    }

    /// A clone of a local stand-in for GitHub: `origin` fetches from it, and its push URL
    /// names the hosted repository, so the issue's repository is found. Returns the stand-in
    /// and the clone, on `main`.
    fn clone_of_hosted() -> (TestRepo, TestRepo) {
        let origin = TestRepo::script("write a.txt one\n commit one");
        let clone = TestRepo::clone_of(&origin);
        clone.git(&[
            "config",
            "remote.origin.pushurl",
            "https://github.com/octo-org/hello-world.git",
        ]);
        (origin, clone)
    }

    /// `check_out_linked_branch` for `name` in `clone`, as the branch dialog's job runs it.
    fn check_out_linked(clone: &TestRepo, name: &str) -> Result<CheckoutOutcome, RefError> {
        let repo = Repository::discover(clone.path()).unwrap();
        check_out_linked_branch(
            &repo,
            &hello(),
            name,
            7,
            &lycoris_git::GitEnv::hermetic(clone.home()),
            |_| {},
            &lycoris_git::Interrupt::new(),
        )
    }

    /// Every local branch with its commit and upstream, and where `HEAD` is: what a refused
    /// linked branch must leave as it was.
    fn local_state(clone: &TestRepo) -> String {
        format!(
            "{}\nHEAD {}",
            clone.git(&[
                "for-each-ref",
                "--format=%(refname) %(objectname) %(upstream)",
                "refs/heads",
            ]),
            clone.git(&["symbolic-ref", "HEAD"])
        )
    }

    #[test]
    fn a_linked_branch_tracks_the_remote_branch_github_made() {
        let (origin, clone) = clone_of_hosted();
        origin.run("write a.txt two\n commit two");
        origin.git(&["branch", "7-x", "main"]);
        let outcome = check_out_linked(&clone, "7-x");
        assert!(
            matches!(outcome, Ok(CheckoutOutcome::Switched)),
            "{outcome:?}"
        );
        assert_eq!(clone.git(&["branch", "--show-current"]).trim(), "7-x");
        assert_eq!(
            clone.rev_parse("HEAD"),
            origin.rev_parse("7-x"),
            "at GitHub's commit, which the job fetched"
        );
        assert_eq!(
            clone
                .git(&["rev-parse", "--abbrev-ref", "7-x@{upstream}"])
                .trim(),
            "origin/7-x"
        );
        let repo = Repository::discover(clone.path()).unwrap();
        assert_eq!(issue_for_branch(&repo, "7-x").unwrap(), Some(7));
    }

    #[test]
    fn a_linked_branch_never_replaces_a_local_branch_of_its_name() {
        let (origin, clone) = clone_of_hosted();
        // The clone already has a `7-x` with work GitHub's branch does not have.
        clone.git(&["switch", "-q", "-c", "7-x"]);
        clone.run("write local.txt mine\n commit mine");
        clone.git(&["switch", "-q", "main"]);
        origin.git(&["branch", "7-x", "main"]);
        let before = local_state(&clone);

        let taken = check_out_linked(&clone, "7-x");
        assert!(
            matches!(&taken, Err(RefError::Exists { name }) if name == "7-x"),
            "{taken:?}"
        );
        assert_eq!(
            local_state(&clone),
            before,
            "the local branch keeps its commit, has no upstream, and HEAD stays on main"
        );
        let repo = Repository::discover(clone.path()).unwrap();
        assert_eq!(
            issue_for_branch(&repo, "7-x").unwrap(),
            None,
            "and it is not linked to the issue"
        );
    }

    #[test]
    fn a_linked_branch_with_a_name_git_would_misread_is_refused_with_nothing_changed() {
        let (origin, clone) = clone_of_hosted();
        origin.run("write a.txt two\n commit two");
        origin.git(&["branch", "7-x", "main"]);
        let before = local_state(&clone);
        // An option, a revision expression that resolves (`origin/main~1` exists), a range,
        // a reflog selector, a name with a space, and the one name git reserves.
        for name in [
            "-f",
            "--force",
            "main~1",
            "main..7-x",
            "7-x@{1}",
            "7 x",
            "HEAD",
        ] {
            let refused = check_out_linked(&clone, name);
            assert!(refused.is_err(), "{name:?}: {refused:?}");
            assert_eq!(local_state(&clone), before, "{name:?} changed nothing");
        }
        // `main~1` and `HEAD` name commits the fetch brought, so they get as far as the
        // branch itself, which git's own name check refuses.
        for name in ["main~1", "HEAD"] {
            let refused = check_out_linked(&clone, name);
            assert!(
                matches!(refused, Err(RefError::InvalidName { .. })),
                "{name:?}: {refused:?}"
            );
        }
        let links = clone.git_output(&["config", "--get-regexp", "^branch\\..*\\.lycorisissue$"]);
        assert_eq!(
            String::from_utf8_lossy(&links.stdout),
            "",
            "no issue link was written for a refused name"
        );
    }

    #[test]
    fn a_linked_branch_never_overwrites_uncommitted_work() {
        let (origin, clone) = clone_of_hosted();
        // GitHub's branch changes a.txt; so does the uncommitted work here.
        origin.run("write a.txt theirs\n commit theirs");
        origin.git(&["branch", "7-x", "main"]);
        clone.write("a.txt", "mine, not committed\n");

        let outcome = check_out_linked(&clone, "7-x");
        assert!(
            matches!(&outcome, Ok(CheckoutOutcome::WouldOverwrite { paths }) if paths.len() == 1),
            "{outcome:?}"
        );
        assert_eq!(
            clone.read("a.txt"),
            b"mine, not committed\n",
            "the work is still there"
        );
        assert_eq!(
            clone.git(&["branch", "--show-current"]).trim(),
            "main",
            "and the clone stays on its branch"
        );
        assert_eq!(
            clone.rev_parse("7-x"),
            origin.rev_parse("7-x"),
            "the branch exists for a later switch"
        );
    }

    /// A list page of the `issues_list` fixture's first node, renumbered to `numbers` with
    /// `updatedAt` days ago as given, most recent first.
    fn issue_page(rows: &[(u64, u32)], next: bool) -> lycoris_github::IssuePage {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../lycoris-github/tests/fixtures/issues_list.json"
        ))
        .unwrap();
        let node = &fixture["exchanges"][0]["response"]["body"]["data"]["repository"]["issues"]["nodes"]
            [0];
        let rows: Vec<String> = rows
            .iter()
            .map(|(number, day)| {
                let mut node = node.clone();
                node["number"] = (*number).into();
                node["updatedAt"] = format!("2026-11-{day:02}T08:00:00Z").into();
                node.to_string()
            })
            .collect();
        lycoris_github::IssuePage {
            issues: rows
                .iter()
                .map(|row| lycoris_github::IssueSummary::from_row_json(row).unwrap())
                .collect(),
            total: u64::try_from(rows.len()).unwrap_or(u64::MAX),
            next: next.then(|| "cursor".to_owned()),
            has_issues_enabled: true,
            permission: lycoris_github::RepoPermission::None,
            rows,
        }
    }

    fn cached_numbers(scope: &super::IssueListScope, cache: &lycoris_store::CacheDb) -> Vec<u64> {
        use crate::github::scope::GitHubScope as _;
        scope
            .read_cache(cache)
            .unwrap()
            .map_or_else(Vec::new, |list| {
                list.issues.iter().map(|issue| issue.number).collect()
            })
    }

    #[test]
    fn issues_that_left_the_open_list_are_dropped_from_its_cache() {
        use crate::github::scope::GitHubScope as _;
        let root = tempfile::tempdir().unwrap();
        let cache =
            lycoris_store::CacheDb::open(&lycoris_store::Paths::under(root.path())).unwrap();
        let open = super::IssueListScope::new("github.com", repo(), IssueTab::Open, "");
        let write = |rows: &[(u64, u32)], next: bool| {
            let list = super::IssueList::from_page(issue_page(rows, next));
            open.write_cache(&cache, &list).unwrap();
        };

        write(&[(3, 20), (2, 15), (1, 10)], false);
        // #3 closed (it would be the newest); #1 is older than the page's oldest, so with
        // more pages to come it may still be open on page two.
        write(&[(2, 15)], true);
        assert_eq!(cached_numbers(&open, &cache), [2, 1]);

        // The complete list: #1 closed too.
        write(&[(2, 15)], false);
        assert_eq!(cached_numbers(&open, &cache), [2]);
    }

    #[test]
    fn pinned_issues_are_cached_with_the_plain_lists() {
        use crate::github::scope::GitHubScope as _;
        let root = tempfile::tempdir().unwrap();
        let cache =
            lycoris_store::CacheDb::open(&lycoris_store::Paths::under(root.path())).unwrap();
        let open = super::IssueListScope::new("github.com", repo(), IssueTab::Open, "");
        let closed = super::IssueListScope::new("github.com", repo(), IssueTab::Closed, "");
        let pinned_page = issue_page(&[(100, 1)], false);
        let pinned = lycoris_github::PinnedIssues {
            issues: pinned_page.issues,
            rows: pinned_page.rows,
        };
        let list = super::IssueList::from_page(issue_page(&[(2, 15)], false)).with_pinned(pinned);
        open.write_cache(&cache, &list).unwrap();

        let pinned_numbers = |scope: &super::IssueListScope| {
            scope
                .read_cache(&cache)
                .unwrap()
                .map_or_else(Vec::new, |list| {
                    list.pinned
                        .iter()
                        .map(|issue| issue.number)
                        .collect::<Vec<_>>()
                })
        };
        assert_eq!(
            pinned_numbers(&open),
            [100],
            "a cached list draws its pinned issues"
        );
        assert_eq!(
            pinned_numbers(&closed),
            Vec::<u64>::new(),
            "the closed tab has no rows cached, so nothing reads"
        );
    }

    /// A search belongs to no issue: it ages out once it was not made for 90 days, where every
    /// search ever typed used to stay in the cache.
    #[test]
    fn a_search_ages_out_of_the_cache() {
        use crate::github::scope::GitHubScope as _;
        let root = tempfile::tempdir().unwrap();
        let cache =
            lycoris_store::CacheDb::open(&lycoris_store::Paths::under(root.path())).unwrap();
        let search = super::IssueListScope::new("github.com", repo(), IssueTab::Open, "label:bug");
        let list = super::IssueList::from_page(issue_page(&[(2, 15)], false));
        search.write_cache(&cache, &list).unwrap();
        let days = |days| chrono::Utc::now() + chrono::TimeDelta::days(days);

        cache.evict(days(89)).unwrap();
        assert_eq!(cached_numbers(&search, &cache), [2]);
        cache.evict(days(91)).unwrap();
        assert_eq!(cached_numbers(&search, &cache), Vec::<u64>::new());
    }
}
