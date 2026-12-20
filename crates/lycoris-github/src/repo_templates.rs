//! Template repositories: the templates the signed-in user can create a repository
//! from ([`Client::template_repositories`]) and creating one
//! ([`Client::create_from_template`]).
//!
//! The list comes from the user's own, their organizations' and their collaborations'
//! repositories, newest push first. GitHub's `repositories` connection cannot filter by
//! template, so up to [`MAX_TEMPLATE_PAGES`] pages of 100 are read and the templates among
//! them kept; a user with more repositories than that sees the templates among the most
//! recently pushed ones. Callers read once per account per run and keep the answer.
//!
//! Creating is one mutation (`cloneTemplateRepository`); the answer names the new repository
//! and the URLs git clones it from. GitHub fills the new repository in the background, so a
//! clone started right away may find it empty for a moment.
//!
//! ```no_run
//! # async fn example(client: &lycoris_github::Client) -> Result<(), lycoris_github::ApiError> {
//! use lycoris_github::{NewFromTemplate, TemplateVisibility};
//!
//! let available = client.template_repositories().await?;
//! if let (Some(template), Some(owner)) = (available.templates.first(), available.owners.first()) {
//!     let created = client
//!         .create_from_template(&NewFromTemplate {
//!             template_id: template.id.clone(),
//!             owner_id: owner.id.clone(),
//!             name: "new-service".to_owned(),
//!             description: None,
//!             visibility: TemplateVisibility::Private,
//!             include_all_branches: false,
//!         })
//!         .await?;
//!     tracing::debug!(url = %created.url, "created from a template");
//! }
//! # Ok(())
//! # }
//! ```
//!
//! Errors: a name that is taken, or an owner the user may not create repositories for, come
//! back as [`ApiError`] with GitHub's message.

use serde::{Deserialize, Serialize};

use crate::graphql::{GraphQlOperation, OperationKind};
use crate::{ApiError, Client};

/// How many pages of 100 repositories [`Client::template_repositories`] reads at most.
pub const MAX_TEMPLATE_PAGES: usize = 3;

/// A repository marked as a template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateRepository {
    /// GitHub's node id, which creating from it needs.
    pub id: String,
    /// The login of its owner.
    pub owner: String,
    /// Its name.
    pub name: String,
    /// Its description, when it has one.
    pub description: Option<String>,
    /// Whether it is private (or internal).
    pub private: bool,
}

/// Someone a new repository can belong to: the signed-in user or one of their organizations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateOwner {
    /// GitHub's node id.
    pub id: String,
    /// The login.
    pub login: String,
}

/// What [`Client::template_repositories`] returns.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TemplateRepositories {
    /// The templates, most recently pushed first.
    pub templates: Vec<TemplateRepository>,
    /// Who may own a new repository: the signed-in user first, then the organizations they
    /// can create repositories in.
    pub owners: Vec<TemplateOwner>,
}

/// Who can see the new repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum TemplateVisibility {
    /// Everyone.
    Public,
    /// Only those given access.
    Private,
    /// Everyone in the owner's enterprise.
    Internal,
}

/// A repository to create from a template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewFromTemplate {
    /// The template's node id ([`TemplateRepository::id`]).
    pub template_id: String,
    /// The new owner's node id ([`TemplateOwner::id`]).
    pub owner_id: String,
    /// The new repository's name.
    pub name: String,
    /// Its description; `None` leaves it empty.
    pub description: Option<String>,
    /// Who can see it.
    pub visibility: TemplateVisibility,
    /// Copy every branch of the template instead of only its default branch.
    pub include_all_branches: bool,
}

/// The repository GitHub created from a template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreatedFromTemplate {
    /// The login of its owner.
    pub owner: String,
    /// Its name.
    pub name: String,
    /// Its page, which is also what git clones over HTTPS.
    pub url: String,
    /// What git clones over SSH.
    pub ssh_url: String,
    /// Whether it is private.
    pub private: bool,
}

/// `TemplateRepositories` (`graphql/template_repositories.graphql`).
struct ListTemplates;

#[derive(Serialize)]
struct PageVariables {
    after: Option<String>,
}

#[derive(Deserialize)]
struct ListData {
    viewer: WireViewer,
}

#[derive(Deserialize)]
struct WireViewer {
    id: String,
    login: String,
    organizations: Nodes<WireOrganization>,
    repositories: WireRepositories,
}

#[derive(Deserialize)]
struct Nodes<T> {
    #[serde(default = "Vec::new")]
    nodes: Vec<Option<T>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireOrganization {
    id: String,
    login: String,
    viewer_can_create_repositories: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireRepositories {
    page_info: PageInfo,
    #[serde(default)]
    nodes: Vec<Option<WireRepository>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PageInfo {
    has_next_page: bool,
    end_cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireRepository {
    id: String,
    name: String,
    is_template: bool,
    is_private: bool,
    description: Option<String>,
    owner: WireOwner,
}

#[derive(Deserialize)]
struct WireOwner {
    login: String,
}

impl GraphQlOperation for ListTemplates {
    const NAME: &'static str = "TemplateRepositories";
    const DOCUMENT: &'static str = include_str!("graphql/template_repositories.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = PageVariables;
    type Data = ListData;
}

/// `CloneTemplate` (`graphql/clone_template.graphql`).
struct CloneTemplate;

#[derive(Serialize)]
struct CloneVariables {
    input: CloneInput,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CloneInput {
    repository_id: String,
    owner_id: String,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    visibility: TemplateVisibility,
    include_all_branches: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CloneData {
    clone_template_repository: Option<ClonePayload>,
}

#[derive(Deserialize)]
struct ClonePayload {
    repository: Option<WireCreated>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireCreated {
    name: String,
    url: String,
    ssh_url: String,
    is_private: bool,
    owner: WireOwner,
}

impl GraphQlOperation for CloneTemplate {
    const NAME: &'static str = "CloneTemplate";
    const DOCUMENT: &'static str = include_str!("graphql/clone_template.graphql");
    const KIND: OperationKind = OperationKind::Mutation;
    type Variables = CloneVariables;
    type Data = CloneData;
}

impl Client {
    /// The template repositories the signed-in user can create from, and who may own the new
    /// repository. Reads at most [`MAX_TEMPLATE_PAGES`] pages; see the module documentation.
    #[tracing::instrument(skip_all)]
    pub async fn template_repositories(&self) -> Result<TemplateRepositories, ApiError> {
        let mut found = TemplateRepositories::default();
        let mut after = None;
        for page in 0..MAX_TEMPLATE_PAGES {
            let data = self
                .graphql::<ListTemplates>(&PageVariables {
                    after: after.take(),
                })
                .await?;
            let viewer = data.viewer;
            if page == 0 {
                found.owners.push(TemplateOwner {
                    id: viewer.id,
                    login: viewer.login,
                });
                found.owners.extend(
                    viewer
                        .organizations
                        .nodes
                        .into_iter()
                        .flatten()
                        .filter(|organization| organization.viewer_can_create_repositories)
                        .map(|organization| TemplateOwner {
                            id: organization.id,
                            login: organization.login,
                        }),
                );
            }
            found.templates.extend(
                viewer
                    .repositories
                    .nodes
                    .into_iter()
                    .flatten()
                    .filter(|repository| repository.is_template)
                    .map(|repository| TemplateRepository {
                        id: repository.id,
                        owner: repository.owner.login,
                        name: repository.name,
                        description: repository
                            .description
                            .filter(|description| !description.trim().is_empty()),
                        private: repository.is_private,
                    }),
            );
            let page_info = viewer.repositories.page_info;
            match page_info.end_cursor {
                Some(cursor) if page_info.has_next_page => after = Some(cursor),
                _ => break,
            }
        }
        Ok(found)
    }

    /// Creates a repository from a template and returns where it is. One mutation; nothing
    /// is cloned.
    #[tracing::instrument(skip_all)]
    pub async fn create_from_template(
        &self,
        new: &NewFromTemplate,
    ) -> Result<CreatedFromTemplate, ApiError> {
        let variables = CloneVariables {
            input: CloneInput {
                repository_id: new.template_id.clone(),
                owner_id: new.owner_id.clone(),
                name: new.name.clone(),
                description: new
                    .description
                    .clone()
                    .filter(|description| !description.trim().is_empty()),
                visibility: new.visibility,
                include_all_branches: new.include_all_branches,
            },
        };
        let data = self.graphql::<CloneTemplate>(&variables).await?;
        let created = data
            .clone_template_repository
            .and_then(|payload| payload.repository)
            .ok_or(ApiError::NotFound)?;
        Ok(CreatedFromTemplate {
            owner: created.owner.login,
            name: created.name,
            url: created.url,
            ssh_url: created.ssh_url,
            private: created.is_private,
        })
    }
}
