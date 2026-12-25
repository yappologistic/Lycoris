//! Repositories: [`RepoRef`] names one, [`Repo`] is its metadata, [`RepoSummary`] a row in the
//! clone dialog's list of the user's repositories. Publishing lists the accounts a
//! repository can be created under ([`Owner`]) and creates it ([`NewRepo`]).

use std::fmt;
use std::hash::{Hash, Hasher};

use chrono::{DateTime, Utc};
use http::{Method, StatusCode};
use serde::{Deserialize, Serialize};

use crate::client::{FromBody, decode};
use crate::error::{self, ApiError};
use crate::pagination::{Page, PageCursor};
use crate::{Client, Fetched};

/// `owner/name` of a repository on the client's host. Two that differ only in case are equal:
/// they are the same repository.
#[derive(Debug, Clone)]
pub struct RepoRef {
    /// The owning user or organisation.
    pub owner: String,
    /// The repository name.
    pub name: String,
}

/// GitHub's names ignore ASCII case: `git clone` of `Ada/Widgets` works for `ada/widgets`, and
/// GitHub's answers spell the name its own way.
impl PartialEq for RepoRef {
    fn eq(&self, other: &RepoRef) -> bool {
        self.owner.eq_ignore_ascii_case(&other.owner) && self.name.eq_ignore_ascii_case(&other.name)
    }
}

impl Eq for RepoRef {}

impl Hash for RepoRef {
    fn hash<H: Hasher>(&self, state: &mut H) {
        for part in [&self.owner, &self.name] {
            for byte in part.bytes() {
                state.write_u8(byte.to_ascii_lowercase());
            }
            // No name holds this byte, so where one ends counts too.
            state.write_u8(0xff);
        }
    }
}

impl RepoRef {
    /// Names a repository.
    pub fn new(owner: impl Into<String>, name: impl Into<String>) -> RepoRef {
        RepoRef {
            owner: owner.into(),
            name: name.into(),
        }
    }
}

impl fmt::Display for RepoRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.owner, self.name)
    }
}

/// A repository's metadata (`GET /repos/{owner}/{repo}`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repo {
    /// The numeric id, stable across renames and transfers.
    pub id: u64,
    /// The GraphQL node id.
    pub node_id: String,
    /// `owner/name`, where the repository lives now (after any rename or transfer).
    pub full_name: RepoRef,
    /// Private or internal rather than public.
    pub private: bool,
    /// Whether this is a fork.
    pub fork: bool,
    /// Archived repositories are read-only.
    pub archived: bool,
    /// The default branch (the usual base of a pull request).
    pub default_branch: String,
    /// The repository's page on the web.
    pub html_url: String,
    /// The HTTPS clone URL.
    pub clone_url: String,
    /// The SSH clone URL.
    pub ssh_url: String,
    /// The repository this one was forked from, for forks.
    pub parent: Option<RepoRef>,
    /// The token's permissions, when GitHub reports them (it does for authenticated requests).
    pub permissions: Option<Permissions>,
}

/// What the token's user may do in a repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "mirrors GitHub's independent permission flags one to one"
)]
pub struct Permissions {
    /// Full administration.
    pub admin: bool,
    /// Manage the repository without access to sensitive actions.
    pub maintain: bool,
    /// Push to branches (and so open pull requests from them).
    pub push: bool,
    /// Manage issues and pull requests without write access.
    pub triage: bool,
    /// Read and clone.
    pub pull: bool,
}

/// One of the user's repositories, as the clone dialog lists them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoSummary {
    /// `owner/name`.
    pub full_name: RepoRef,
    /// The description, when there is one.
    pub description: Option<String>,
    /// Private or internal rather than public.
    pub private: bool,
    /// Whether this is a fork.
    pub fork: bool,
    /// Archived repositories are read-only.
    pub archived: bool,
    /// The last push, for "recently active" ordering.
    pub pushed_at: Option<DateTime<Utc>>,
    /// The HTTPS clone URL.
    pub clone_url: String,
    /// The SSH clone URL.
    pub ssh_url: String,
}

/// An account a repository can be created under: the signed-in user or one of their
/// organisations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owner {
    /// The login (`octocat`, `github`).
    pub login: String,
    /// User or organisation.
    pub kind: OwnerKind,
    /// The avatar image URL.
    pub avatar_url: String,
}

/// Whether an [`Owner`] is the user or an organisation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OwnerKind {
    /// The signed-in user.
    User,
    /// An organisation the user is an active member of.
    Organization,
}

/// A repository to create. It starts empty: publishing pushes the local history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NewRepo {
    /// The name.
    pub name: String,
    /// The description, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Private rather than public.
    pub private: bool,
}

const REPO_ROUTE: &str = "GET /repos/{owner}/{repo}";
const MY_REPOS_ROUTE: &str = "GET /user/repos";
const MEMBERSHIPS_ROUTE: &str = "GET /user/memberships/orgs";
const CREATE_USER_REPO_ROUTE: &str = "POST /user/repos";
const CREATE_ORG_REPO_ROUTE: &str = "POST /orgs/{org}/repos";

/// Pages of 100 organisation memberships read at most.
const MAX_MEMBERSHIP_PAGES: usize = 5;

/// Results per page for list endpoints (GitHub's maximum).
pub(crate) const PER_PAGE: &str = "100";

#[derive(Deserialize)]
pub(crate) struct WireOwner {
    pub(crate) login: String,
}

/// Owner and name of a repository object nested in another response.
#[derive(Deserialize)]
pub(crate) struct WireRepoName {
    pub(crate) name: String,
    pub(crate) owner: WireOwner,
}

impl From<WireRepoName> for RepoRef {
    fn from(wire: WireRepoName) -> RepoRef {
        RepoRef::new(wire.owner.login, wire.name)
    }
}

#[derive(Deserialize)]
struct WireRepo {
    id: u64,
    node_id: String,
    name: String,
    owner: WireOwner,
    private: bool,
    fork: bool,
    #[serde(default)]
    archived: bool,
    default_branch: String,
    html_url: String,
    clone_url: String,
    ssh_url: String,
    parent: Option<WireRepoName>,
    permissions: Option<Permissions>,
}

#[derive(Deserialize)]
struct WireMembership {
    organization: WireOrganization,
}

#[derive(Deserialize)]
struct WireOrganization {
    login: String,
    avatar_url: String,
}

#[derive(Deserialize)]
struct WireRepoSummary {
    name: String,
    owner: WireOwner,
    description: Option<String>,
    private: bool,
    fork: bool,
    #[serde(default)]
    archived: bool,
    pushed_at: Option<DateTime<Utc>>,
    clone_url: String,
    ssh_url: String,
}

impl FromBody for Repo {
    fn from_body(body: &[u8]) -> Result<Repo, ApiError> {
        let wire: WireRepo = decode(REPO_ROUTE, body)?;
        Ok(Repo {
            id: wire.id,
            node_id: wire.node_id,
            full_name: RepoRef::new(wire.owner.login, wire.name),
            private: wire.private,
            fork: wire.fork,
            archived: wire.archived,
            default_branch: wire.default_branch,
            html_url: wire.html_url,
            clone_url: wire.clone_url,
            ssh_url: wire.ssh_url,
            parent: wire.parent.map(RepoRef::from),
            permissions: wire.permissions,
        })
    }
}

impl From<WireRepoSummary> for RepoSummary {
    fn from(wire: WireRepoSummary) -> RepoSummary {
        RepoSummary {
            full_name: RepoRef::new(wire.owner.login, wire.name),
            description: wire.description,
            private: wire.private,
            fork: wire.fork,
            archived: wire.archived,
            pushed_at: wire.pushed_at,
            clone_url: wire.clone_url,
            ssh_url: wire.ssh_url,
        }
    }
}

impl Client {
    /// A repository's metadata, revalidated with `etag` when one is cached. GitHub follows
    /// renames, so [`Repo::full_name`] may differ from the name asked for.
    #[tracing::instrument(skip_all)]
    pub async fn repo(
        &self,
        owner: &str,
        name: &str,
        etag: Option<&str>,
    ) -> Result<Fetched<Repo>, ApiError> {
        let url = self.rest_url(&["repos", owner, name]);
        self.get_fetched(url, REPO_ROUTE, etag).await
    }

    /// One page of the repositories the user owns, collaborates on or can reach through an
    /// organisation, most recently pushed first, 100 per page. Start with
    /// [`PageCursor::first`] and follow [`Page::next`]; the clone dialog filters them by name as
    /// they stream in.
    #[tracing::instrument(skip_all)]
    pub async fn my_repos(&self, page: PageCursor) -> Result<Page<RepoSummary>, ApiError> {
        let mut first = self.rest_url(&["user", "repos"]);
        first
            .query_pairs_mut()
            .append_pair("per_page", PER_PAGE)
            .append_pair("sort", "pushed");
        let url = self.page_url(page, first)?;
        let (items, response) = self
            .get_json::<Vec<WireRepoSummary>>(url, MY_REPOS_ROUTE)
            .await?;
        Ok(Page {
            items: items.into_iter().map(RepoSummary::from).collect(),
            next: self.next_cursor(&response),
        })
    }

    /// The accounts a new repository can be created under: the viewer first, then the
    /// organisations they are an active member of, by login. Whether an organisation lets its
    /// members create repositories is its own setting; GitHub answers a refused
    /// [`create_repo`](Self::create_repo) with 403.
    ///
    /// Listing organisations needs the `read:org` scope. A token without it (GitHub answers
    /// 403 or 404 there) still gets the viewer alone rather than an error, since publishing
    /// under the user's own account works without it.
    #[tracing::instrument(skip_all)]
    pub async fn repo_owners(&self) -> Result<Vec<Owner>, ApiError> {
        let viewer = self.viewer().await?;
        let mut owners = vec![Owner {
            login: viewer.login,
            kind: OwnerKind::User,
            avatar_url: viewer.avatar_url,
        }];
        let mut first = self.rest_url(&["user", "memberships", "orgs"]);
        first
            .query_pairs_mut()
            .append_pair("state", "active")
            .append_pair("per_page", PER_PAGE);
        let mut organizations = Vec::new();
        let mut cursor = Some(PageCursor::first());
        for _ in 0..MAX_MEMBERSHIP_PAGES {
            let Some(page) = cursor.take() else { break };
            let url = self.page_url(page, first.clone())?;
            let (memberships, response) = match self
                .get_json::<Vec<WireMembership>>(url, MEMBERSHIPS_ROUTE)
                .await
            {
                Ok(page) => page,
                Err(
                    ApiError::NotFound
                    | ApiError::Http {
                        status: StatusCode::FORBIDDEN,
                        ..
                    },
                ) => {
                    tracing::debug!("the token cannot list organisations; offering the user only");
                    break;
                }
                Err(error) => return Err(error),
            };
            organizations.extend(memberships.into_iter().map(|membership| Owner {
                login: membership.organization.login,
                kind: OwnerKind::Organization,
                avatar_url: membership.organization.avatar_url,
            }));
            cursor = self.next_cursor(&response);
        }
        organizations.sort_by_key(|owner| owner.login.to_lowercase());
        owners.extend(organizations);
        Ok(owners)
    }

    /// Creates an empty repository under `owner` (`POST /user/repos` for the user,
    /// `POST /orgs/{org}/repos` for an organisation). A name that is taken is
    /// [`ApiError::Validation`] with GitHub's message ("name already exists on this
    /// account"). Never retried: a retry could create a second repository.
    #[tracing::instrument(skip_all)]
    pub async fn create_repo(&self, owner: &Owner, new: &NewRepo) -> Result<Repo, ApiError> {
        let (url, route) = match owner.kind {
            OwnerKind::User => (self.rest_url(&["user", "repos"]), CREATE_USER_REPO_ROUTE),
            OwnerKind::Organization => (
                self.rest_url(&["orgs", &owner.login, "repos"]),
                CREATE_ORG_REPO_ROUTE,
            ),
        };
        let payload =
            serde_json::to_vec(new).map_err(|source| ApiError::Decode { route, source })?;
        let request = self
            .request(Method::POST, url, route)?
            .body("application/json", payload);
        let response = self.send(request).await?;
        if !response.status.is_success() {
            return Err(error::from_response(&response));
        }
        Repo::from_body(&response.body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_that_differ_only_in_case_are_one_repository() {
        let typed = RepoRef::new("Ada", "Widgets");
        assert_eq!(typed, RepoRef::new("ada", "widgets"));
        assert_ne!(typed, RepoRef::new("ada", "widget"));
        assert_ne!(RepoRef::new("ab", "c"), RepoRef::new("a", "bc"));
        let known = std::collections::HashSet::from([typed]);
        assert!(known.contains(&RepoRef::new("ada", "WIDGETS")));
    }

    #[test]
    fn a_new_repo_without_a_description_sends_no_description_key() {
        let new = NewRepo {
            name: "Hello-World".to_owned(),
            description: None,
            private: true,
        };
        assert_eq!(
            serde_json::to_value(&new).ok(),
            Some(serde_json::json!({ "name": "Hello-World", "private": true }))
        );
    }
}
