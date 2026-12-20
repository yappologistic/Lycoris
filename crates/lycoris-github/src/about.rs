//! What github.com shows beside a repository's README: its "About" facts ([`RepoAbout`],
//! one GraphQL round trip) and its top contributors ([`Contributors`], one conditional REST
//! `GET`).
//!
//! Both are read rarely (once per repository per run, by the Code screen's overview) and
//! cached by their raw bodies: [`FromBody`] decodes a cached body again, so the models can
//! change without a cache migration.
//!
//! The languages bar of github.com's column is not read.

use serde::Deserialize;

use crate::client::{Fetched, FromBody, decode};
use crate::graphql::{GraphQlOperation, OperationKind};
use crate::repos::RepoRef;
use crate::{ApiError, Client};

/// How many contributors are read: github.com's column shows about this many avatars.
pub const CONTRIBUTORS_SHOWN: usize = 12;

const CONTRIBUTORS_ROUTE: &str = "GET /repos/{owner}/{repo}/contributors";

/// A repository's "About" facts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepoAbout {
    /// The description, when one is set.
    pub description: Option<String>,
    /// The website, when one is set.
    pub homepage: Option<String>,
    /// The topics, in GitHub's order.
    pub topics: Vec<String>,
    /// How many users starred the repository.
    pub stars: u64,
    /// How many forks it has.
    pub forks: u64,
    /// How many users watch it.
    pub watchers: u64,
    /// The licence GitHub detected: its SPDX id (`MIT`), or its name when it has no id
    /// (`Other`).
    pub license: Option<String>,
    /// The default branch, when the repository has commits.
    pub default_branch: Option<String>,
    /// Whether the repository is archived (read-only).
    pub archived: bool,
}

/// `RepositoryAbout` (`graphql/repository_about.graphql`).
struct About;

#[derive(serde::Serialize)]
struct Variables {
    owner: String,
    name: String,
}

impl GraphQlOperation for About {
    const NAME: &'static str = "RepositoryAbout";
    const DOCUMENT: &'static str = include_str!("graphql/repository_about.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = Variables;
    type Data = serde_json::Value;
}

#[derive(Deserialize)]
struct Data {
    repository: Option<WireRepository>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireRepository {
    description: Option<String>,
    homepage_url: Option<String>,
    is_archived: bool,
    stargazer_count: u64,
    fork_count: u64,
    watchers: WireCount,
    license_info: Option<WireLicense>,
    default_branch_ref: Option<WireRef>,
    repository_topics: WireTopics,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireCount {
    total_count: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireLicense {
    name: String,
    spdx_id: Option<String>,
}

#[derive(Deserialize)]
struct WireRef {
    name: String,
}

#[derive(Deserialize)]
struct WireTopics {
    nodes: Vec<Option<WireRepositoryTopic>>,
}

#[derive(Deserialize)]
struct WireRepositoryTopic {
    topic: WireRef,
}

/// `text` when it says something: GitHub answers an unset description or website with
/// `null` or with an empty string.
fn said(text: Option<String>) -> Option<String> {
    text.map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

impl FromBody for RepoAbout {
    /// Decodes the `data` of a `RepositoryAbout` answer (what [`Client::repo_about`]
    /// returned to cache).
    fn from_body(body: &[u8]) -> Result<RepoAbout, ApiError> {
        let data: Data = decode(About::NAME, body)?;
        let repository = data.repository.ok_or(ApiError::NotFound)?;
        Ok(RepoAbout {
            description: said(repository.description),
            homepage: said(repository.homepage_url),
            topics: repository
                .repository_topics
                .nodes
                .into_iter()
                .flatten()
                .map(|node| node.topic.name)
                .collect(),
            stars: repository.stargazer_count,
            forks: repository.fork_count,
            watchers: repository.watchers.total_count,
            // "NOASSERTION" is SPDX for "a licence file GitHub could not identify".
            license: repository.license_info.map(|license| {
                match said(license.spdx_id).filter(|id| id != "NOASSERTION") {
                    Some(id) => id,
                    None => license.name,
                }
            }),
            default_branch: repository.default_branch_ref.map(|branch| branch.name),
            archived: repository.is_archived,
        })
    }
}

/// One of a repository's contributors.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Contributor {
    /// The login.
    pub login: String,
    /// The avatar image URL.
    pub avatar_url: String,
    /// How many commits GitHub credits to them.
    pub contributions: u64,
}

/// A repository's top contributors, the most commits first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Contributors(pub Vec<Contributor>);

/// A contributor as the API lists it: anonymous contributors have no login.
#[derive(Deserialize)]
struct WireContributor {
    login: Option<String>,
    avatar_url: Option<String>,
    #[serde(default)]
    contributions: u64,
}

impl FromBody for Contributors {
    /// Decodes a contributors page. An empty body is an empty list: GitHub answers
    /// `204 No Content` for a repository without commits.
    fn from_body(body: &[u8]) -> Result<Contributors, ApiError> {
        if body.iter().all(u8::is_ascii_whitespace) {
            return Ok(Contributors::default());
        }
        let wire: Vec<WireContributor> = decode(CONTRIBUTORS_ROUTE, body)?;
        Ok(Contributors(
            wire.into_iter()
                .filter_map(|contributor| {
                    Some(Contributor {
                        login: contributor.login?,
                        avatar_url: contributor.avatar_url?,
                        contributions: contributor.contributions,
                    })
                })
                .collect(),
        ))
    }
}

impl Client {
    /// The "About" facts of `repo`, and the raw `data` to cache ([`FromBody`] restores the
    /// same value). [`ApiError::NotFound`] when the repository does not exist or the token
    /// cannot see it. One GraphQL call, cost 1.
    #[tracing::instrument(skip_all)]
    pub async fn repo_about(&self, repo: &RepoRef) -> Result<(RepoAbout, Vec<u8>), ApiError> {
        let data = self
            .graphql::<About>(&Variables {
                owner: repo.owner.clone(),
                name: repo.name.clone(),
            })
            .await?;
        let body = serde_json::to_vec(&data).map_err(|source| ApiError::Decode {
            route: About::NAME,
            source,
        })?;
        Ok((RepoAbout::from_body(&body)?, body))
    }

    /// The [`CONTRIBUTORS_SHOWN`] top contributors of `repo`, conditional on `etag`: an
    /// unchanged list is a 304, which costs no rate limit.
    #[tracing::instrument(skip_all)]
    pub async fn contributors(
        &self,
        repo: &RepoRef,
        etag: Option<&str>,
    ) -> Result<Fetched<Contributors>, ApiError> {
        let mut url = self.rest_url(&[
            "repos",
            repo.owner.as_str(),
            repo.name.as_str(),
            "contributors",
        ]);
        url.query_pairs_mut()
            .append_pair("per_page", &CONTRIBUTORS_SHOWN.to_string());
        self.get_fetched(url, CONTRIBUTORS_ROUTE, etag).await
    }
}
