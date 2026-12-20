//! The pull requests a commit belongs to: `GET
//! /repos/{owner}/{repo}/commits/{sha}/pulls`.
//!
//! History's commit page shows "Pull request #123" for a commit whose message does not name
//! one. GitHub answers with the pull requests that contain the commit: the merged one for a
//! commit on the default branch, the open ones for a commit pushed to a branch. A commit
//! GitHub has not seen (never pushed) has none, which is an answer, not a failure.

use serde::Deserialize;

use crate::Client;
use crate::error::ApiError;
use crate::pulls::PullState;
use crate::repos::RepoRef;

const ROUTE: &str = "GET /repos/{owner}/{repo}/commits/{sha}/pulls";

/// How many pull requests one lookup reads. A commit is in one pull request, sometimes two
/// (a backport); the page is never followed.
const PER_PAGE: &str = "10";

/// A pull request that contains a commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitPull {
    /// Its number.
    pub number: u64,
    /// Its title.
    pub title: String,
    /// Open, closed or merged.
    pub state: PullState,
    /// Whether it is a draft.
    pub draft: bool,
}

impl Client {
    /// The pull requests that contain commit `sha` of `repo`, as GitHub orders them (the
    /// merged one first for a commit of the default branch). Empty for a commit GitHub does
    /// not have.
    #[tracing::instrument(skip_all)]
    pub async fn commit_pulls(
        &self,
        repo: &RepoRef,
        sha: &str,
    ) -> Result<Vec<CommitPull>, ApiError> {
        let mut url = self.rest_url(&[
            "repos",
            repo.owner.as_str(),
            repo.name.as_str(),
            "commits",
            sha,
            "pulls",
        ]);
        url.query_pairs_mut().append_pair("per_page", PER_PAGE);
        match self.get_json::<Vec<Wire>>(url, ROUTE).await {
            Ok((pulls, _)) => Ok(pulls.into_iter().map(CommitPull::from).collect()),
            // "No commit found for SHA": the commit was never pushed.
            Err(ApiError::NotFound | ApiError::Validation { .. }) => Ok(Vec::new()),
            Err(error) => Err(error),
        }
    }
}

/// A pull request as the REST API lists it; only what the row shows.
#[derive(Deserialize)]
struct Wire {
    number: u64,
    title: String,
    state: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    merged_at: Option<String>,
}

impl From<Wire> for CommitPull {
    fn from(wire: Wire) -> CommitPull {
        let state = if wire.merged_at.is_some() {
            PullState::Merged
        } else if wire.state == "open" {
            PullState::Open
        } else {
            PullState::Closed
        };
        CommitPull {
            number: wire.number,
            title: wire.title,
            state,
            draft: wire.draft,
        }
    }
}
