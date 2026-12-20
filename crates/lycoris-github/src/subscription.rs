//! Watching a repository: reading the viewer's current notification subscription
//! (`viewerSubscription`) and changing it through `updateSubscription` (Participating /
//! `UNSUBSCRIBED`, All activity / `SUBSCRIBED`, Ignore / `IGNORED`).
//!
//! GitHub's "Custom" notification levels (releases, issues, pull requests) are not exposed in
//! the public GraphQL or REST APIs; callers link to the repository page on GitHub for those.

use serde::{Deserialize, Serialize};

use crate::client::Client;
use crate::error::ApiError;
use crate::graphql::{GraphQlOperation, OperationKind};
use crate::pulls::Subscription;
use crate::repos::RepoRef;

/// The viewer's current subscription to a repository, together with the repository's GraphQL
/// node id needed by `updateSubscription`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepositorySubscription {
    /// The repository's GraphQL node id (passed as `subscribableId`).
    pub id: String,
    /// The viewer's subscription state.
    pub state: Subscription,
}

#[derive(Serialize)]
struct RepoVariables {
    owner: String,
    name: String,
}

#[derive(Deserialize)]
struct RepoSubData {
    repository: Option<RepoSubNode>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RepoSubNode {
    id: String,
    viewer_subscription: Option<Subscription>,
}

/// `repository_subscription.graphql`.
struct RepositorySubscriptionQuery;

impl GraphQlOperation for RepositorySubscriptionQuery {
    const NAME: &'static str = "RepositorySubscription";
    const DOCUMENT: &'static str = include_str!("graphql/repository_subscription.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = RepoVariables;
    type Data = RepoSubData;
}

#[derive(Serialize)]
struct UpdateVariables {
    id: String,
    state: Subscription,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateSubData {
    update_subscription: Option<UpdateSubPayload>,
}

#[derive(Deserialize)]
struct UpdateSubPayload {
    subscribable: Option<SubscribableNode>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SubscribableNode {
    viewer_subscription: Option<Subscription>,
}

/// Reuses `update_subscription.graphql` for repositories and threads alike.
struct UpdateSubscriptionMutation;

impl GraphQlOperation for UpdateSubscriptionMutation {
    const NAME: &'static str = "UpdateSubscription";
    const DOCUMENT: &'static str = include_str!("graphql/update_subscription.graphql");
    const KIND: OperationKind = OperationKind::Mutation;
    type Variables = UpdateVariables;
    type Data = UpdateSubData;
}

impl Client {
    /// Reads the viewer's current notification subscription for `repo` and its GraphQL node id.
    #[tracing::instrument(skip_all)]
    pub async fn repository_subscription(
        &self,
        repo: &RepoRef,
    ) -> Result<RepositorySubscription, ApiError> {
        let variables = RepoVariables {
            owner: repo.owner.clone(),
            name: repo.name.clone(),
        };
        let data = self
            .graphql::<RepositorySubscriptionQuery>(&variables)
            .await?;
        let node = data.repository.ok_or(ApiError::NotFound)?;
        Ok(RepositorySubscription {
            id: node.id,
            // GitHub returns null only when the viewer cannot subscribe; treat as unsubscribed.
            state: node
                .viewer_subscription
                .unwrap_or(Subscription::Unsubscribed),
        })
    }

    /// Updates the viewer's notification subscription for `subscribable_id` (a repository, issue
    /// or pull request node id) to `state` and returns the state GitHub recorded.
    #[tracing::instrument(skip_all)]
    pub async fn update_subscription(
        &self,
        subscribable_id: &str,
        state: Subscription,
    ) -> Result<Subscription, ApiError> {
        let variables = UpdateVariables {
            id: subscribable_id.to_owned(),
            state,
        };
        let data = self
            .graphql::<UpdateSubscriptionMutation>(&variables)
            .await?;
        Ok(data
            .update_subscription
            .and_then(|payload| payload.subscribable)
            .and_then(|node| node.viewer_subscription)
            .unwrap_or(state))
    }
}
