//! A pull request's deployments: the deployments of its head commit, as the
//! detail's sidebar lists them, the latest one per environment with its state and the URL
//! it was deployed to.
//!
//! They come with the pull request itself (`headDeployments` in `pull_detail.graphql`,
//! `Commit.deployments` per docs.github.com/en/graphql/reference/objects#commit, read
//! 2026-12-05), so showing them costs no request of its own and they draw from the cached
//! detail like the rest of the sidebar.

use chrono::{DateTime, Utc};
use serde::Deserialize;

use crate::timeline::DeploymentState;

/// The latest deployment to one environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deployment {
    /// The environment's name ("production", "preview").
    pub environment: String,
    /// Its latest status, `None` before it has one.
    pub state: Option<DeploymentState>,
    /// Where it is deployed (the status's `environmentUrl`), for "View deployment".
    pub url: Option<String>,
    /// When the deployment was made.
    pub created_at: DateTime<Utc>,
}

/// `headDeployments`: the pull request's last commit with its deployments.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct WireHeadDeployments {
    #[serde(default)]
    nodes: Vec<Option<WireHeadCommit>>,
}

#[derive(Debug, Deserialize)]
struct WireHeadCommit {
    commit: WireDeployedCommit,
}

#[derive(Debug, Deserialize)]
struct WireDeployedCommit {
    deployments: Option<WireDeploymentNodes>,
}

#[derive(Debug, Deserialize)]
struct WireDeploymentNodes {
    #[serde(default)]
    nodes: Vec<Option<WireDeployment>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireDeployment {
    environment: Option<String>,
    created_at: DateTime<Utc>,
    latest_status: Option<WireDeploymentStatus>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireDeploymentStatus {
    state: DeploymentState,
    environment_url: Option<String>,
}

/// The latest deployment per environment, newest first. A deployment without an environment
/// is left out: there is nothing to name it by.
pub(crate) fn latest_per_environment(wire: WireHeadDeployments) -> Vec<Deployment> {
    let mut all: Vec<Deployment> = wire
        .nodes
        .into_iter()
        .flatten()
        .filter_map(|head| head.commit.deployments)
        .flat_map(|deployments| deployments.nodes.into_iter().flatten())
        .filter_map(|deployment| {
            let environment = deployment.environment.filter(|name| !name.is_empty())?;
            let (state, url) = deployment.latest_status.map_or((None, None), |status| {
                (Some(status.state), status.environment_url)
            });
            Some(Deployment {
                environment,
                state,
                url: url.filter(|url| !url.is_empty()),
                created_at: deployment.created_at,
            })
        })
        .collect();
    // Newest first; the first of each environment is then its latest.
    all.sort_by_key(|deployment| std::cmp::Reverse(deployment.created_at));
    let mut seen = std::collections::HashSet::new();
    all.retain(|deployment| seen.insert(deployment.environment.clone()));
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wire(value: serde_json::Value) -> WireHeadDeployments {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn the_latest_deployment_of_each_environment_is_kept_newest_first() {
        let deployments = latest_per_environment(wire(serde_json::json!({ "nodes": [{ "commit": {
            "deployments": { "nodes": [
                { "environment": "production", "createdAt": "2026-12-04T09:00:00Z",
                  "latestStatus": { "state": "INACTIVE", "environmentUrl": "https://old.example.com" } },
                { "environment": "preview", "createdAt": "2026-12-04T09:10:00Z",
                  "latestStatus": { "state": "SUCCESS", "environmentUrl": "https://preview.example.com" } },
                { "environment": "production", "createdAt": "2026-12-04T09:20:00Z",
                  "latestStatus": { "state": "IN_PROGRESS", "environmentUrl": "" } },
                { "environment": null, "createdAt": "2026-12-04T09:30:00Z", "latestStatus": null },
                { "environment": "staging", "createdAt": "2026-12-04T09:05:00Z", "latestStatus": null }
            ] }
        } }] })));
        let summary: Vec<_> = deployments
            .iter()
            .map(|d| (d.environment.as_str(), d.state, d.url.as_deref()))
            .collect();
        assert_eq!(
            summary,
            [
                ("production", Some(DeploymentState::InProgress), None),
                (
                    "preview",
                    Some(DeploymentState::Success),
                    Some("https://preview.example.com")
                ),
                ("staging", None, None),
            ]
        );
    }

    #[test]
    fn a_body_cached_before_deployments_were_read_has_none() {
        assert_eq!(latest_per_environment(WireHeadDeployments::default()), []);
    }
}
