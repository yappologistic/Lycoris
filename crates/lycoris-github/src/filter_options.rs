//! What a repository's list filters offer to choose from ([`RepoFilterOptions`]): its labels,
//! open milestones and assignable people, read in one GraphQL round trip
//! ([`Client::repo_filter_options`]) for the Author, Label, Milestone, Assignee and reviewer
//! menus of the pull request and issue lists.
//!
//! One request per repository: 100 of each, which covers nearly every repository; when a
//! repository has more, [`RepoFilterOptions::more_labels`] and its siblings say so, and the
//! menus accept a typed name the list does not hold. The caller caches the raw `data`
//! ([`FromBody`] decodes it again), so the model can change without a cache migration.
//!
//! Projects are not here: listing a repository's projects needs the `read:project` scope,
//! which neither the `gh` session nor the documented token scopes carry (checked against
//! github.com on 2026-12-05).

use serde::Deserialize;

use crate::client::{FromBody, decode};
use crate::graphql::{GraphQlOperation, OperationKind};
use crate::labels::{Label, Milestone};
use crate::repos::RepoRef;
use crate::users::UserSummary;
use crate::{ApiError, Client};

/// The choices a repository gives its list filters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepoFilterOptions {
    /// The labels, by name.
    pub labels: Vec<Label>,
    /// The open milestones, the soonest due first.
    pub milestones: Vec<Milestone>,
    /// The people who can be assigned (collaborators and, in an organization, its members
    /// with access).
    pub people: Vec<UserSummary>,
    /// Whether the repository has more labels than `labels` holds.
    pub more_labels: bool,
    /// Whether the repository has more open milestones than `milestones` holds.
    pub more_milestones: bool,
    /// Whether more people can be assigned than `people` holds.
    pub more_people: bool,
}

/// `RepoFilterOptions` (`graphql/repo_filter_options.graphql`).
struct Options;

#[derive(serde::Serialize)]
struct Variables {
    owner: String,
    name: String,
}

impl GraphQlOperation for Options {
    const NAME: &'static str = "RepoFilterOptions";
    const DOCUMENT: &'static str = include_str!("graphql/repo_filter_options.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = Variables;
    type Data = serde_json::Value;
}

#[derive(Deserialize)]
struct Data {
    repository: Option<Repository>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repository {
    labels: Nodes<Label>,
    milestones: Nodes<Milestone>,
    assignable_users: Nodes<WireUser>,
}

/// A connection's first page; null nodes are skipped.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Nodes<T> {
    total_count: u64,
    nodes: Vec<Option<T>>,
}

impl<T> Nodes<T> {
    /// The nodes, and whether the connection holds more than this page.
    fn split(self) -> (Vec<T>, bool) {
        let nodes: Vec<T> = self.nodes.into_iter().flatten().collect();
        let more = usize::try_from(self.total_count).unwrap_or(usize::MAX) > nodes.len();
        (nodes, more)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireUser {
    login: String,
    database_id: Option<u64>,
    name: Option<String>,
    avatar_url: String,
}

impl FromBody for RepoFilterOptions {
    /// Decodes the `data` of a `RepoFilterOptions` answer (what
    /// [`Client::repo_filter_options`] returned to cache).
    fn from_body(body: &[u8]) -> Result<RepoFilterOptions, ApiError> {
        let data: Data = decode(Options::NAME, body)?;
        let repository = data.repository.ok_or(ApiError::NotFound)?;
        let (labels, more_labels) = repository.labels.split();
        let (milestones, more_milestones) = repository.milestones.split();
        let (people, more_people) = repository.assignable_users.split();
        Ok(RepoFilterOptions {
            labels,
            milestones,
            people: people
                .into_iter()
                .map(|user| UserSummary {
                    login: user.login,
                    id: user.database_id,
                    // An empty display name is no name.
                    name: user.name.filter(|name| !name.trim().is_empty()),
                    avatar_url: user.avatar_url,
                })
                .collect(),
            more_labels,
            more_milestones,
            more_people,
        })
    }
}

impl Client {
    /// The filter choices of `repo`, and the raw `data` to cache ([`FromBody`] restores the
    /// same value). [`ApiError::NotFound`] when the repository does not exist or the token
    /// cannot see it. One GraphQL call, cost 1.
    #[tracing::instrument(skip_all)]
    pub async fn repo_filter_options(
        &self,
        repo: &RepoRef,
    ) -> Result<(RepoFilterOptions, Vec<u8>), ApiError> {
        let data = self
            .graphql::<Options>(&Variables {
                owner: repo.owner.clone(),
                name: repo.name.clone(),
            })
            .await?;
        let body = serde_json::to_vec(&data).map_err(|source| ApiError::Decode {
            route: Options::NAME,
            source,
        })?;
        Ok((RepoFilterOptions::from_body(&body)?, body))
    }
}
