//! The metadata an issue or pull request carries in the conversation sidebar: [`Label`]s,
//! assignees and the [`Milestone`]. The repository's labels and open milestones feed the
//! pickers; the writes go through the issues endpoints, which serve pull requests too (a
//! pull request is an issue with code).
//!
//! Endpoints (REST, docs.github.com/en/rest/issues, API version 2026-03-10):
//! `GET /repos/{owner}/{repo}/labels`, `GET /repos/{owner}/{repo}/milestones`,
//! `POST /repos/{owner}/{repo}/issues/{number}/labels`,
//! `DELETE /repos/{owner}/{repo}/issues/{number}/labels/{name}`,
//! `POST` and `DELETE /repos/{owner}/{repo}/issues/{number}/assignees`, and
//! `PATCH /repos/{owner}/{repo}/issues/{number}` with `milestone`.
//!
//! Writes are queueable [`WriteRequest`]s. They add or remove exactly what changed rather than replacing the whole set, so an edit
//! made on GitHub meanwhile by someone else survives.

use chrono::{DateTime, Utc};
use serde::Deserialize;

use crate::Client;
use crate::client::WriteRequest;
use crate::error::ApiError;
use crate::pagination::PageCursor;
use crate::repos::RepoRef;

/// A label: a name and a colour.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Deserialize)]
pub struct Label {
    /// The name, unique within the repository (case-insensitively).
    pub name: String,
    /// The colour as six hexadecimal digits without `#` (`d73a4a`). Views show it only as a
    /// small dot.
    pub color: String,
    /// The description, when the repository set one.
    #[serde(default)]
    pub description: Option<String>,
}

/// A milestone of a repository.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Milestone {
    /// The number, which the issues endpoints take.
    pub number: u64,
    /// The title.
    pub title: String,
    /// The due date, when one is set.
    #[serde(default, alias = "dueOn")]
    pub due_on: Option<DateTime<Utc>>,
    /// The description, when one is set.
    #[serde(default)]
    pub description: Option<String>,
}

const LABELS_ROUTE: &str = "GET /repos/{owner}/{repo}/labels";
const MILESTONES_ROUTE: &str = "GET /repos/{owner}/{repo}/milestones";

/// The page size of the listings (GitHub's maximum).
const PER_PAGE: &str = "100";

/// Upper bound on pages read per listing, so a repository with thousands of labels costs
/// at most this many requests; pickers filter what was read.
const MAX_PAGES: usize = 10;

impl Client {
    /// Every label of the repository (up to 1,000), in GitHub's order (by name).
    #[tracing::instrument(skip_all)]
    pub async fn labels(&self, repo: &RepoRef) -> Result<Vec<Label>, ApiError> {
        let mut first = self.rest_url(&["repos", &repo.owner, &repo.name, "labels"]);
        first.query_pairs_mut().append_pair("per_page", PER_PAGE);
        self.all_pages(first, LABELS_ROUTE).await
    }

    /// The repository's open milestones (up to 1,000), the soonest due first, as GitHub
    /// sorts them by default.
    #[tracing::instrument(skip_all)]
    pub async fn milestones(&self, repo: &RepoRef) -> Result<Vec<Milestone>, ApiError> {
        let mut first = self.rest_url(&["repos", &repo.owner, &repo.name, "milestones"]);
        first
            .query_pairs_mut()
            .append_pair("state", "open")
            .append_pair("sort", "due_on")
            .append_pair("direction", "asc")
            .append_pair("per_page", PER_PAGE);
        self.all_pages(first, MILESTONES_ROUTE).await
    }

    /// Reads up to [`MAX_PAGES`] pages of a REST listing that starts at `first`.
    async fn all_pages<T: serde::de::DeserializeOwned>(
        &self,
        first: url::Url,
        route: &'static str,
    ) -> Result<Vec<T>, ApiError> {
        let mut items = Vec::new();
        let mut cursor = Some(PageCursor::first());
        for _ in 0..MAX_PAGES {
            let Some(page) = cursor.take() else { break };
            let url = self.page_url(page, first.clone())?;
            let (page_items, response) = self.get_json::<Vec<T>>(url, route).await?;
            items.extend(page_items);
            cursor = self.next_cursor(&response);
        }
        Ok(items)
    }
}

impl WriteRequest {
    /// Adds `names` to issue or pull request `number`; labels it already has are kept.
    /// GitHub answers with the labels afterwards. A label that does not exist yet is created
    /// only for users with write access (others get a 422).
    pub fn add_labels(repo: &RepoRef, number: u64, names: &[String]) -> WriteRequest {
        let number = number.to_string();
        WriteRequest::post(
            &issue_path(repo, &number, &["labels"]),
            Some(serde_json::json!({ "labels": names })),
        )
    }

    /// Removes label `name` from issue or pull request `number`. A label it does not have
    /// is a 404.
    pub fn remove_label(repo: &RepoRef, number: u64, name: &str) -> WriteRequest {
        let number = number.to_string();
        WriteRequest::delete(&issue_path(repo, &number, &["labels", name]), None)
    }

    /// Assigns `logins` to issue or pull request `number` (GitHub allows ten assignees and
    /// silently ignores logins that cannot be assigned).
    pub fn add_assignees(repo: &RepoRef, number: u64, logins: &[String]) -> WriteRequest {
        let number = number.to_string();
        WriteRequest::post(
            &issue_path(repo, &number, &["assignees"]),
            Some(serde_json::json!({ "assignees": logins })),
        )
    }

    /// Unassigns `logins` from issue or pull request `number`.
    pub fn remove_assignees(repo: &RepoRef, number: u64, logins: &[String]) -> WriteRequest {
        let number = number.to_string();
        WriteRequest::delete(
            &issue_path(repo, &number, &["assignees"]),
            Some(serde_json::json!({ "assignees": logins })),
        )
    }

    /// Puts issue or pull request `number` in milestone `milestone` (its number), or takes
    /// it out of its milestone with `None`.
    pub fn set_milestone(repo: &RepoRef, number: u64, milestone: Option<u64>) -> WriteRequest {
        let number = number.to_string();
        WriteRequest::patch(
            &issue_path(repo, &number, &[]),
            serde_json::json!({ "milestone": milestone }),
        )
    }
}

/// The path segments of `repos/{owner}/{repo}/issues/{number}` followed by `rest`.
fn issue_path<'a>(repo: &'a RepoRef, number: &'a str, rest: &[&'a str]) -> Vec<&'a str> {
    let mut path = vec![
        "repos",
        repo.owner.as_str(),
        repo.name.as_str(),
        "issues",
        number,
    ];
    path.extend_from_slice(rest);
    path
}
