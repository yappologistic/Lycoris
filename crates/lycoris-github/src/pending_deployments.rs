//! Deployment review: the environments a workflow run is waiting on, and approving
//! or rejecting them.
//!
//! A run whose job targets a protected environment stops in `waiting` until the
//! environment's rules pass: a required reviewer approves, or its wait timer runs out.
//! `GET /repos/{owner}/{repo}/actions/runs/{run_id}/pending_deployments` lists those
//! environments ([`Client::pending_deployments`]); `POST` to the same path reviews them
//! ([`DeploymentReview`], a queued write).
//!
//! Source: "Get pending deployments for a workflow run" and "Review pending deployments for
//! a workflow run" in GitHub's `OpenAPI` description for API version 2026-03-10, read
//! 2026-12-06. The review's body is `environment_ids` (integers), `state` (`approved` or
//! `rejected`) and `comment`, all three required, so a review without words sends an empty
//! comment. Only environments with `current_user_can_approve` may be named: GitHub refuses
//! the others.

use chrono::{DateTime, Utc};
use http::Method;
use serde::{Deserialize, Serialize};

use crate::Client;
use crate::client::{WriteRequest, decode};
use crate::error::ApiError;
use crate::repos::RepoRef;

const PENDING_ROUTE: &str = "GET /repos/{owner}/{repo}/actions/runs/{run_id}/pending_deployments";

/// One environment a run is waiting on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingDeployment {
    /// The environment's id, which a review names.
    pub environment_id: u64,
    /// The environment's name ("production").
    pub environment: String,
    /// The environment's deployment history on GitHub.
    pub html_url: Option<String>,
    /// The wait timer in minutes; 0 when the environment has none.
    pub wait_timer_minutes: u32,
    /// When the wait timer started, once it has.
    pub wait_timer_started_at: Option<DateTime<Utc>>,
    /// Whether the signed-in account is one of the required reviewers.
    pub current_user_can_approve: bool,
    /// Who may approve: users by login, teams by name. One approval is enough.
    pub reviewers: Vec<DeploymentReviewer>,
}

impl PendingDeployment {
    /// When the wait timer lets the deployment through, when one is running.
    pub fn timer_ends_at(&self) -> Option<DateTime<Utc>> {
        let started = self.wait_timer_started_at?;
        (self.wait_timer_minutes > 0)
            .then(|| started + chrono::TimeDelta::minutes(i64::from(self.wait_timer_minutes)))
    }
}

/// A user or a team that may approve a deployment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeploymentReviewer {
    /// A user, by login.
    User(String),
    /// A team, by name.
    Team(String),
}

impl DeploymentReviewer {
    /// The reviewer as the rules line shows it: `@login` or the team's name.
    pub fn label(&self) -> String {
        match self {
            DeploymentReviewer::User(login) => format!("@{login}"),
            DeploymentReviewer::Team(name) => name.clone(),
        }
    }
}

#[derive(Deserialize)]
struct WirePending {
    environment: WireEnvironment,
    #[serde(default)]
    wait_timer: u32,
    wait_timer_started_at: Option<DateTime<Utc>>,
    #[serde(default)]
    current_user_can_approve: bool,
    #[serde(default)]
    reviewers: Vec<WireReviewer>,
}

#[derive(Deserialize)]
struct WireEnvironment {
    id: u64,
    name: String,
    html_url: Option<String>,
}

#[derive(Deserialize)]
struct WireReviewer {
    #[serde(rename = "type")]
    kind: Option<String>,
    reviewer: Option<WireReviewerEntity>,
}

/// A user (`login`) or a team (`name`).
#[derive(Deserialize)]
struct WireReviewerEntity {
    login: Option<String>,
    name: Option<String>,
}

impl From<WirePending> for PendingDeployment {
    fn from(wire: WirePending) -> PendingDeployment {
        let reviewers = wire
            .reviewers
            .into_iter()
            .filter_map(|reviewer| {
                let entity = reviewer.reviewer?;
                match reviewer.kind.as_deref() {
                    Some("Team") => entity.name.map(DeploymentReviewer::Team),
                    // A reviewer type added later is shown by whichever name it has.
                    _ => entity
                        .login
                        .map(DeploymentReviewer::User)
                        .or(entity.name.map(DeploymentReviewer::Team)),
                }
            })
            .collect();
        PendingDeployment {
            environment_id: wire.environment.id,
            environment: wire.environment.name,
            html_url: wire.environment.html_url,
            wait_timer_minutes: wire.wait_timer,
            wait_timer_started_at: wire.wait_timer_started_at,
            current_user_can_approve: wire.current_user_can_approve,
            reviewers,
        }
    }
}

/// What a review decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ReviewVerdict {
    /// Let the deployment run.
    Approved,
    /// Refuse it: the waiting jobs fail.
    Rejected,
}

impl ReviewVerdict {
    /// The wire value of `state`.
    pub fn as_wire(self) -> &'static str {
        match self {
            ReviewVerdict::Approved => "approved",
            ReviewVerdict::Rejected => "rejected",
        }
    }
}

/// A review of a run's pending deployments, as a [`WriteRequest`] for the write queue
/// (`POST …/runs/{id}/pending_deployments`), which sends it exactly once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeploymentReview {
    /// The waiting run.
    pub run_id: u64,
    /// The environments reviewed, by id.
    pub environment_ids: Vec<u64>,
    /// Approve or reject.
    pub verdict: ReviewVerdict,
    /// The reviewer's words; may be empty.
    pub comment: String,
}

impl DeploymentReview {
    /// What the write does, in plain words, for the list of pending writes.
    pub fn label(&self) -> &'static str {
        match self.verdict {
            ReviewVerdict::Approved => "Approve deployment",
            ReviewVerdict::Rejected => "Reject deployment",
        }
    }

    /// The request for `repo`.
    pub fn request(&self, repo: &RepoRef) -> WriteRequest {
        let run = self.run_id.to_string();
        WriteRequest::post(
            &[
                "repos",
                &repo.owner,
                &repo.name,
                "actions",
                "runs",
                &run,
                "pending_deployments",
            ],
            Some(serde_json::json!({
                "environment_ids": self.environment_ids,
                "state": self.verdict.as_wire(),
                "comment": self.comment,
            })),
        )
    }
}

impl Client {
    /// The environments run `run_id` is waiting on, in GitHub's order; empty when it waits
    /// on none (any more).
    #[tracing::instrument(skip_all)]
    pub async fn pending_deployments(
        &self,
        repo: &RepoRef,
        run_id: u64,
    ) -> Result<Vec<PendingDeployment>, ApiError> {
        let run = run_id.to_string();
        let url = self.rest_url(&[
            "repos",
            &repo.owner,
            &repo.name,
            "actions",
            "runs",
            &run,
            "pending_deployments",
        ]);
        let response = self
            .send_ok(self.request(Method::GET, url, PENDING_ROUTE)?)
            .await?;
        let wire: Vec<WirePending> = decode(PENDING_ROUTE, &response.body)?;
        Ok(wire.into_iter().map(PendingDeployment::from).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_timer_ends_after_its_minutes_and_only_once_started() {
        let started = DateTime::from_timestamp(1_796_365_200, 0).unwrap();
        let pending = |minutes, started_at| PendingDeployment {
            environment_id: 1,
            environment: "staging".to_owned(),
            html_url: None,
            wait_timer_minutes: minutes,
            wait_timer_started_at: started_at,
            current_user_can_approve: false,
            reviewers: Vec::new(),
        };
        assert_eq!(
            pending(30, Some(started)).timer_ends_at(),
            Some(started + chrono::TimeDelta::minutes(30))
        );
        assert_eq!(pending(30, None).timer_ends_at(), None);
        assert_eq!(pending(0, Some(started)).timer_ends_at(), None);
    }

    #[test]
    fn reviewers_read_as_users_and_teams() {
        assert_eq!(
            DeploymentReviewer::User("octocat".to_owned()).label(),
            "@octocat"
        );
        assert_eq!(
            DeploymentReviewer::Team("Justice League".to_owned()).label(),
            "Justice League"
        );
    }
}
