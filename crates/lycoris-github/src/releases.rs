//! A repository's releases ([`ReleasesPage`]): name, tag, dates, the Latest, Pre-release
//! and Draft marks, the notes (Markdown) and the uploaded assets, read a page of
//! [`RELEASES_PAGE`] at a time, newest first ([`Client::releases`]).
//!
//! Writing: [`ReleaseForm`] is what a release says (tag, where a new tag is made, title,
//! notes, draft and pre-release); [`ReleaseForm::create`] and [`ReleaseForm::update`] build the
//! queued writes (`POST` and `PATCH /repos/{owner}/{repo}/releases[/{id}]`) and
//! [`ReleaseId::delete`] the `DELETE`. [`SavedRelease`] reads GitHub's answer to the first two.
//! [`Client::generate_release_notes`] asks GitHub to write notes from the merged pull requests
//! since the previous release (`POST …/releases/generate-notes`); it changes nothing, so it is
//! sent at once rather than queued. The uploaded files are the `release_assets` module's.
//!
//! The source archives github.com lists under every release are not in the API's answer; they
//! are plain URLs of the tag ([`Release::source_archive`]).

use chrono::{DateTime, Utc};
use http::Method;
use serde::{Deserialize, Serialize};

use crate::client::{FromBody, WriteRequest, decode};
use crate::error;
use crate::graphql::{GraphQlOperation, OperationKind};
use crate::repos::RepoRef;
use crate::{ApiError, Client, RequestClass};

/// How many releases one read returns at most (the query's `first`).
pub const RELEASES_PAGE: usize = 20;

/// A file uploaded to a release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseAsset {
    /// The file name.
    pub name: String,
    /// The size in bytes.
    pub size: u64,
    /// How often it was downloaded.
    pub downloads: u64,
    /// Where it downloads from.
    pub url: String,
    /// The media type the uploader gave it.
    pub content_type: String,
}

/// One release.
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts, each as the API reports it"
)]
pub struct Release {
    /// Its REST id, which edits and deletes address; `None` in a list cached by an older
    /// build (the next refresh brings it).
    pub id: Option<ReleaseId>,
    /// The title, when it has one (else the tag stands for it).
    pub name: Option<String>,
    /// The tag.
    pub tag: String,
    /// Whether this is the repository's latest release.
    pub is_latest: bool,
    /// Whether it is marked as a pre-release.
    pub is_prerelease: bool,
    /// Whether it is an unpublished draft.
    pub is_draft: bool,
    /// When it was created.
    pub created_at: DateTime<Utc>,
    /// When it was published; `None` for a draft.
    pub published_at: Option<DateTime<Utc>>,
    /// Its page on GitHub.
    pub url: String,
    /// The notes, as Markdown.
    pub notes: Option<String>,
    /// Who published it.
    pub author: Option<String>,
    /// The commit the tag points at, when the tag exists.
    pub commit: Option<String>,
    /// The uploaded files, in GitHub's order.
    pub assets: Vec<ReleaseAsset>,
    /// Whether the release has more assets than `assets` holds.
    pub more_assets: bool,
}

/// The archive formats GitHub builds of every tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveFormat {
    /// `.zip`
    Zip,
    /// `.tar.gz`
    TarGz,
}

impl ArchiveFormat {
    /// The file extension, without the leading dot.
    pub fn extension(self) -> &'static str {
        match self {
            ArchiveFormat::Zip => "zip",
            ArchiveFormat::TarGz => "tar.gz",
        }
    }
}

impl Release {
    /// What heads the release: its title, or its tag when it has none.
    pub fn title(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.tag)
    }

    /// The date the list shows: when it was published, or created for a draft.
    pub fn date(&self) -> DateTime<Utc> {
        self.published_at.unwrap_or(self.created_at)
    }

    /// Where the source of this release's tag downloads from on `host` (`github.com`), as
    /// github.com links it under "Assets". Drafts have no tag yet, so no archive.
    pub fn source_archive(
        &self,
        host: &str,
        repo: &RepoRef,
        format: ArchiveFormat,
    ) -> Option<String> {
        if self.is_draft {
            return None;
        }
        let mut url = url::Url::parse(&format!("https://{host}/")).ok()?;
        url.path_segments_mut()
            .ok()?
            .extend([repo.owner.as_str(), repo.name.as_str(), "archive", "refs", "tags"])
            // A tag may hold slashes (`release/1.0`): each part is its own segment.
            .extend(self.tag.split('/'));
        Some(format!("{url}.{}", format.extension()))
    }
}

/// One page of releases, newest first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReleasesPage {
    /// The releases of this page.
    pub releases: Vec<Release>,
    /// How many releases the repository has (that this token can see).
    pub total: u64,
    /// The cursor of the next page, when there is one.
    pub next: Option<String>,
}

/// `Releases` (`graphql/releases.graphql`).
struct Releases;

#[derive(serde::Serialize)]
struct Variables {
    owner: String,
    name: String,
    after: Option<String>,
}

impl GraphQlOperation for Releases {
    const NAME: &'static str = "Releases";
    const DOCUMENT: &'static str = include_str!("graphql/releases.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = Variables;
    type Data = serde_json::Value;
}

#[derive(Deserialize)]
struct Data {
    repository: Option<WireRepository>,
}

#[derive(Deserialize)]
struct WireRepository {
    releases: WireReleases,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireReleases {
    total_count: u64,
    page_info: WirePageInfo,
    nodes: Vec<Option<WireRelease>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WirePageInfo {
    has_next_page: bool,
    end_cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireRelease {
    /// Absent from lists cached before the id was asked for.
    #[serde(default)]
    database_id: Option<u64>,
    name: Option<String>,
    tag_name: String,
    is_latest: bool,
    is_prerelease: bool,
    is_draft: bool,
    created_at: DateTime<Utc>,
    published_at: Option<DateTime<Utc>>,
    url: String,
    description: Option<String>,
    author: Option<WireAuthor>,
    tag_commit: Option<WireCommit>,
    release_assets: WireAssets,
}

#[derive(Deserialize)]
struct WireAuthor {
    login: String,
}

#[derive(Deserialize)]
struct WireCommit {
    oid: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireAssets {
    total_count: u64,
    nodes: Vec<Option<WireAsset>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireAsset {
    name: String,
    size: u64,
    download_count: u64,
    download_url: String,
    content_type: String,
}

/// `text` when it says something.
fn said(text: Option<String>) -> Option<String> {
    text.filter(|text| !text.trim().is_empty())
}

impl From<WireRelease> for Release {
    fn from(wire: WireRelease) -> Release {
        let assets: Vec<ReleaseAsset> = wire
            .release_assets
            .nodes
            .into_iter()
            .flatten()
            .map(|asset| ReleaseAsset {
                name: asset.name,
                size: asset.size,
                downloads: asset.download_count,
                url: asset.download_url,
                content_type: asset.content_type,
            })
            .collect();
        let more_assets =
            usize::try_from(wire.release_assets.total_count).unwrap_or(usize::MAX) > assets.len();
        Release {
            id: wire.database_id.map(ReleaseId),
            name: said(wire.name),
            tag: wire.tag_name,
            is_latest: wire.is_latest,
            is_prerelease: wire.is_prerelease,
            is_draft: wire.is_draft,
            created_at: wire.created_at,
            published_at: wire.published_at,
            url: wire.url,
            notes: said(wire.description),
            author: wire.author.map(|author| author.login),
            commit: wire.tag_commit.map(|commit| commit.oid),
            assets,
            more_assets,
        }
    }
}

impl FromBody for ReleasesPage {
    /// Decodes the `data` of a `Releases` answer (what [`Client::releases`] returned to
    /// cache).
    fn from_body(body: &[u8]) -> Result<ReleasesPage, ApiError> {
        let data: Data = decode(Releases::NAME, body)?;
        let releases = data.repository.ok_or(ApiError::NotFound)?.releases;
        Ok(ReleasesPage {
            releases: releases
                .nodes
                .into_iter()
                .flatten()
                .map(Release::from)
                .collect(),
            total: releases.total_count,
            next: releases
                .page_info
                .end_cursor
                .filter(|_| releases.page_info.has_next_page),
        })
    }
}

/// A release's REST id (`databaseId` in GraphQL): what edits and deletes address.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ReleaseId(pub u64);

impl ReleaseId {
    /// `DELETE /repos/{owner}/{repo}/releases/{id}`: removes the release and its assets on
    /// GitHub. The tag stays.
    pub fn delete(self, repo: &RepoRef) -> WriteRequest {
        let id = self.0.to_string();
        WriteRequest::delete(&["repos", &repo.owner, &repo.name, "releases", &id], None)
    }

    /// `PATCH /repos/{owner}/{repo}/releases/{id}` with only `draft: false`: publishes a draft
    /// whose text and files are already as they should be.
    pub fn publish(self, repo: &RepoRef) -> WriteRequest {
        let id = self.0.to_string();
        WriteRequest::patch(
            &["repos", &repo.owner, &repo.name, "releases", &id],
            serde_json::json!({ "draft": false }),
        )
    }
}

/// What a release says, as the create and edit endpoints take it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReleaseForm {
    /// The tag the release is for. When the repository has no such tag yet, GitHub makes it at
    /// [`target_commitish`](Self::target_commitish) once the release is published.
    pub tag_name: String,
    /// Where a tag that does not exist yet is made: a branch name or a full commit id. `None`
    /// leaves it to GitHub (the default branch); ignored when the tag exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_commitish: Option<String>,
    /// The title; empty lets the tag stand for it, as on github.com.
    pub name: String,
    /// The notes, as Markdown.
    pub body: String,
    /// Kept unpublished: only people with push access see it, and no tag is made yet.
    pub draft: bool,
    /// Marked as not ready for production.
    pub prerelease: bool,
}

impl ReleaseForm {
    /// `POST /repos/{owner}/{repo}/releases`: a new release. Sending it twice makes a second
    /// release (or a 422 for the same tag), so a copy that may have reached GitHub is only sent
    /// again once the user confirms ([`Resend::Ask`](crate::Resend::Ask)).
    pub fn create(&self, repo: &RepoRef) -> WriteRequest {
        WriteRequest::post(
            &["repos", &repo.owner, &repo.name, "releases"],
            Some(self.json()),
        )
    }

    /// `PATCH /repos/{owner}/{repo}/releases/{id}`: sets on release `id` its tag, the target
    /// when one is given, and each other field of this form that differs from `read`, the
    /// release as it was read when the edit began. A field left as it was is not sent, so a
    /// change made on GitHub meanwhile (a draft someone else published) is kept. Turning
    /// `draft` off publishes a draft.
    pub fn update(&self, read: &ReleaseForm, repo: &RepoRef, id: ReleaseId) -> WriteRequest {
        let id = id.0.to_string();
        let mut body = serde_json::Map::new();
        body.insert("tag_name".to_owned(), self.tag_name.clone().into());
        if let Some(target) = &self.target_commitish {
            body.insert("target_commitish".to_owned(), target.clone().into());
        }
        if self.name != read.name {
            body.insert("name".to_owned(), self.name.clone().into());
        }
        if self.body != read.body {
            body.insert("body".to_owned(), self.body.clone().into());
        }
        if self.draft != read.draft {
            body.insert("draft".to_owned(), self.draft.into());
        }
        if self.prerelease != read.prerelease {
            body.insert("prerelease".to_owned(), self.prerelease.into());
        }
        WriteRequest::patch(
            &["repos", &repo.owner, &repo.name, "releases", &id],
            serde_json::Value::Object(body),
        )
    }

    fn json(&self) -> serde_json::Value {
        // Strings, an option and bools always serialize, so the fallback is never sent.
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }
}

/// A release as GitHub answers a create or an edit: enough to say what was saved and link to
/// it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SavedRelease {
    /// Its REST id.
    pub id: u64,
    /// Its tag.
    pub tag_name: String,
    /// Its title, if any.
    #[serde(default)]
    pub name: Option<String>,
    /// Whether it is still a draft.
    pub draft: bool,
    /// Its page on GitHub.
    pub html_url: String,
}

/// The route [`SavedRelease::from_response`] names in its errors.
const SAVE_ROUTE: &str = "POST /repos/{owner}/{repo}/releases";

impl SavedRelease {
    /// Reads the body of a 2xx answer to [`ReleaseForm::create`] or [`ReleaseForm::update`].
    pub fn from_response(body: &[u8]) -> Result<SavedRelease, ApiError> {
        decode(SAVE_ROUTE, body)
    }
}

/// What [`Client::generate_release_notes`] writes notes for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NotesRequest {
    /// The release's tag (it need not exist yet).
    pub tag_name: String,
    /// Where that tag would be made, when it does not exist yet.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_commitish: Option<String>,
    /// The tag to compare with; `None` lets GitHub pick the previous release.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_tag_name: Option<String>,
}

/// Notes GitHub wrote for a release: a title and a Markdown body listing the merged pull
/// requests and new contributors since the previous release.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct GeneratedNotes {
    /// The suggested title.
    pub name: String,
    /// The notes, as Markdown.
    pub body: String,
}

/// The route generated notes are logged under.
const NOTES_ROUTE: &str = "POST /repos/{owner}/{repo}/releases/generate-notes";

impl Client {
    /// Asks GitHub to write release notes for `request` in `repo`
    /// (`POST /repos/{owner}/{repo}/releases/generate-notes`). Nothing is saved: the answer is
    /// text to put in the form. A 422 ([`ApiError::Validation`]) names what GitHub could not
    /// use (an unknown previous tag); a 404 is a token that cannot write to the repository.
    #[tracing::instrument(skip_all)]
    pub async fn generate_release_notes(
        &self,
        repo: &RepoRef,
        request: &NotesRequest,
    ) -> Result<GeneratedNotes, ApiError> {
        let url = self.rest_url(&[
            "repos",
            &repo.owner,
            &repo.name,
            "releases",
            "generate-notes",
        ]);
        let payload = serde_json::to_vec(request).map_err(|source| ApiError::Decode {
            route: NOTES_ROUTE,
            source,
        })?;
        // A POST that saves nothing: it reads like a query, so it neither waits for nor delays
        // the account's writes.
        let request = self
            .request(Method::POST, url, NOTES_ROUTE)?
            .class(RequestClass::Read)
            .body("application/json", payload);
        let response = self.send(request).await?;
        if !response.status.is_success() {
            return Err(error::from_response(&response));
        }
        decode(NOTES_ROUTE, &response.body)
    }

    /// A page of `repo`'s releases, newest first: the first page, or the one after the
    /// cursor a previous page gave ([`ReleasesPage::next`]). Returns the raw `data` to cache
    /// with it. [`ApiError::NotFound`] when the repository does not exist or the token
    /// cannot see it. One GraphQL call.
    #[tracing::instrument(skip_all)]
    pub async fn releases(
        &self,
        repo: &RepoRef,
        after: Option<&str>,
    ) -> Result<(ReleasesPage, Vec<u8>), ApiError> {
        let data = self
            .graphql::<Releases>(&Variables {
                owner: repo.owner.clone(),
                name: repo.name.clone(),
                after: after.map(str::to_owned),
            })
            .await?;
        let body = serde_json::to_vec(&data).map_err(|source| ApiError::Decode {
            route: Releases::NAME,
            source,
        })?;
        Ok((ReleasesPage::from_body(&body)?, body))
    }
}
