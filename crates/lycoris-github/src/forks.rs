//! Forks: creating one, and bringing one up to date with its parent.
//!
//! - `POST /repos/{owner}/{repo}/forks` ([`NewFork`]) starts a fork. GitHub answers 202 with
//!   the fork's description at once and creates its git data afterwards, so the fork may not
//!   be reachable for a short while: the caller asks for it with
//!   [`Client::repo`](crate::Client::repo) until it answers. No endpoint reports progress.
//! - `POST /repos/{owner}/{repo}/merge-upstream` ([`SyncFork`]) brings a branch of a fork up
//!   to date with the parent's branch of the same name. A 409 means the two cannot be merged
//!   (the fork has commits of its own that conflict): [`ApiError::Http`] with status 409.
//!
//! Both are [`WriteRequest`]s for the queue that sends writes exactly once.
//!
//! Source: "Create a fork" and "Sync a fork branch with the upstream repository" in GitHub's
//! REST reference for API version 2026-03-10 (docs pages
//! <https://docs.github.com/rest/repos/forks#create-a-fork> and
//! <https://docs.github.com/rest/branches/branches#sync-a-fork-branch-with-the-upstream-repository>,
//! read 2026-12-06). The fork body's keys (`organization`, `name`, `default_branch_only`) are
//! all optional; the sync body is `branch`, and its 200 answers `message`, `merge_type`
//! (`merge`, `fast-forward` or `none`) and `base_branch`.

use serde::Deserialize;

use crate::client::{FromBody, WriteRequest, decode};
use crate::error::ApiError;
use crate::repos::RepoRef;

const SYNC_ROUTE: &str = "POST /repos/{owner}/{repo}/merge-upstream";

/// A fork to create, as a [`WriteRequest`] for the write queue.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NewFork {
    /// The organisation to fork into; `None` forks into the account of the token.
    pub organization: Option<String>,
    /// A name for the fork other than the parent's.
    pub name: Option<String>,
}

impl NewFork {
    /// The request that forks `repo`. Only the keys that are set are sent; a fork into the
    /// account under the parent's name sends no body.
    pub fn request(&self, repo: &RepoRef) -> WriteRequest {
        let mut body = serde_json::Map::new();
        if let Some(organization) = &self.organization {
            body.insert("organization".to_owned(), organization.clone().into());
        }
        if let Some(name) = &self.name {
            body.insert("name".to_owned(), name.clone().into());
        }
        WriteRequest::post(
            &["repos", &repo.owner, &repo.name, "forks"],
            (!body.is_empty()).then_some(serde_json::Value::Object(body)),
        )
    }
}

/// Bringing a fork's branch up to date with its parent, as a [`WriteRequest`] for the write
/// queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncFork {
    /// The branch of the fork to update (its default branch, usually).
    pub branch: String,
}

impl SyncFork {
    /// The request for the fork `fork`.
    pub fn request(&self, fork: &RepoRef) -> WriteRequest {
        WriteRequest::post(
            &["repos", &fork.owner, &fork.name, "merge-upstream"],
            Some(serde_json::json!({ "branch": self.branch })),
        )
    }
}

/// How GitHub brought the branch up to date.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncKind {
    /// The branch moved forward to the parent's commit.
    FastForward,
    /// A merge commit was made on the fork.
    Merge,
    /// The branch already had everything.
    UpToDate,
}

/// GitHub's answer to a [`SyncFork`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncOutcome {
    /// What happened.
    pub kind: SyncKind,
    /// GitHub's sentence about it ("Successfully fetched and fast-forwarded from
    /// upstream defunkt:main").
    pub message: String,
    /// The parent branch it was brought up to date with (`defunkt:main`).
    pub base_branch: Option<String>,
}

#[derive(Deserialize)]
struct WireSync {
    #[serde(default)]
    message: String,
    merge_type: Option<String>,
    base_branch: Option<String>,
}

impl FromBody for SyncOutcome {
    fn from_body(body: &[u8]) -> Result<SyncOutcome, ApiError> {
        let wire: WireSync = decode(SYNC_ROUTE, body)?;
        let kind = match wire.merge_type.as_deref() {
            Some("fast-forward") => SyncKind::FastForward,
            Some("merge") => SyncKind::Merge,
            // `none`, and anything newer: nothing is claimed to have moved.
            _ => SyncKind::UpToDate,
        };
        Ok(SyncOutcome {
            kind,
            message: wire.message,
            base_branch: wire.base_branch,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_fork_sends_no_body_and_options_send_only_themselves() {
        let repo = RepoRef::new("octocat", "Hello-World");
        let WriteRequest::Rest { method, path, body } = NewFork::default().request(&repo) else {
            panic!("a REST write");
        };
        assert_eq!(method, "POST");
        assert_eq!(path, ["repos", "octocat", "Hello-World", "forks"]);
        assert_eq!(body, None);

        let named = NewFork {
            organization: Some("octo-org".to_owned()),
            name: None,
        };
        let WriteRequest::Rest { body, .. } = named.request(&repo) else {
            panic!("a REST write");
        };
        assert_eq!(
            body,
            Some(serde_json::json!({ "organization": "octo-org" }))
        );
    }
}
