//! The viewer's "Viewed" marks on a pull request's files: read with GraphQL
//! `pullRequest.files { path viewerViewedState }` (`viewed_files.graphql`), changed with the
//! `markFileAsViewed` and `unmarkFileAsViewed` mutations (docs.github.com/en/graphql/reference/mutations,
//! read 2026-12-05). REST has neither.
//!
//! GraphQL has no ETags: [`Client::viewed_files`] always answers [`Fetched::Fresh`]; its body
//! is the decoded marks, which [`ViewedFiles::from_body`](FromBody::from_body) reads back from
//! a cache. Pages of 100 need the previous cursor, so they are read one after another, at
//! most [`MAX_VIEWED_PAGES`] (GitHub lists at most 3,000 files).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::client::{FromBody, WriteRequest, decode};
use crate::error::ApiError;
use crate::graphql::{GraphQlOperation, OperationKind};
use crate::repos::RepoRef;
use crate::timeline::WirePageInfo;
use crate::{Client, Fetched};

/// Pages of 100 files read at most: GitHub's 3,000-file limit.
pub const MAX_VIEWED_PAGES: usize = 30;

/// The route the marks are decoded under, for error messages.
const VIEWED_ROUTE: &str = "POST /graphql ViewedFiles";

/// The viewer's mark on one file (`FileViewedState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ViewedState {
    /// Marked as viewed.
    Viewed,
    /// Marked once, but the file changed since: shown unticked, with a note.
    Dismissed,
    /// Not marked (GitHub's default, and what an unknown state reads as).
    #[default]
    #[serde(other)]
    Unviewed,
}

/// The viewer's marks, by path. Files absent from the map are [`ViewedState::Unviewed`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ViewedFiles {
    /// The marks by path.
    pub states: BTreeMap<String, ViewedState>,
}

impl ViewedFiles {
    /// The mark on `path`.
    pub fn state(&self, path: &str) -> ViewedState {
        self.states.get(path).copied().unwrap_or_default()
    }

    /// Whether `path` is marked as viewed.
    pub fn is_viewed(&self, path: &str) -> bool {
        self.state(path) == ViewedState::Viewed
    }

    /// How many files are marked as viewed.
    pub fn viewed_count(&self) -> usize {
        self.states
            .values()
            .filter(|state| **state == ViewedState::Viewed)
            .count()
    }
}

impl FromBody for ViewedFiles {
    fn from_body(body: &[u8]) -> Result<ViewedFiles, ApiError> {
        decode(VIEWED_ROUTE, body)
    }
}

/// Variables of `viewed_files.graphql`.
#[derive(Serialize)]
struct ViewedPage {
    owner: String,
    name: String,
    number: u64,
    after: Option<String>,
}

#[derive(Deserialize)]
struct WireData {
    repository: Option<WireRepository>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireRepository {
    pull_request: Option<WirePull>,
}

#[derive(Deserialize)]
struct WirePull {
    files: Option<WireFiles>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireFiles {
    page_info: WirePageInfo,
    #[serde(default)]
    nodes: Vec<Option<WireFile>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireFile {
    path: String,
    viewer_viewed_state: ViewedState,
}

/// `viewed_files.graphql`.
struct ViewedFilesQuery;

impl GraphQlOperation for ViewedFilesQuery {
    const NAME: &'static str = "ViewedFiles";
    const DOCUMENT: &'static str = include_str!("graphql/viewed_files.graphql");
    const KIND: OperationKind = OperationKind::Query;
    type Variables = ViewedPage;
    type Data = WireData;
}

/// `mark_file_viewed.graphql`.
struct MarkViewed;

impl GraphQlOperation for MarkViewed {
    const NAME: &'static str = "MarkFileAsViewed";
    const DOCUMENT: &'static str = include_str!("graphql/mark_file_viewed.graphql");
    const KIND: OperationKind = OperationKind::Mutation;
    type Variables = serde_json::Value;
    type Data = serde_json::Value;
}

/// `unmark_file_viewed.graphql`.
struct UnmarkViewed;

impl GraphQlOperation for UnmarkViewed {
    const NAME: &'static str = "UnmarkFileAsViewed";
    const DOCUMENT: &'static str = include_str!("graphql/unmark_file_viewed.graphql");
    const KIND: OperationKind = OperationKind::Mutation;
    type Variables = serde_json::Value;
    type Data = serde_json::Value;
}

impl Client {
    /// The viewer's marks on the files of pull request `number` in `repo`, every page up to
    /// [`MAX_VIEWED_PAGES`]. A pull request that does not exist, or that the token cannot
    /// see, is [`ApiError::NotFound`].
    #[tracing::instrument(skip_all)]
    pub async fn viewed_files(
        &self,
        repo: &RepoRef,
        number: u64,
    ) -> Result<Fetched<ViewedFiles>, ApiError> {
        let mut viewed = ViewedFiles::default();
        let mut after = None;
        for _ in 0..MAX_VIEWED_PAGES {
            let data = self
                .graphql::<ViewedFilesQuery>(&ViewedPage {
                    owner: repo.owner.clone(),
                    name: repo.name.clone(),
                    number,
                    after: after.take(),
                })
                .await?;
            let files = data
                .repository
                .and_then(|repository| repository.pull_request)
                .ok_or(ApiError::NotFound)?
                .files;
            let Some(files) = files else { break };
            viewed.states.extend(
                files
                    .nodes
                    .into_iter()
                    .flatten()
                    .map(|file| (file.path, file.viewer_viewed_state)),
            );
            after = files.page_info.next();
            if after.is_none() {
                break;
            }
        }
        let body = serde_json::to_vec(&viewed).map_err(|source| ApiError::Decode {
            route: VIEWED_ROUTE,
            source,
        })?;
        Ok(Fetched::Fresh {
            value: viewed,
            etag: None,
            body: body.into(),
        })
    }
}

impl WriteRequest {
    /// Marks `path` as viewed on the pull request with node id `pull_id`.
    pub fn mark_file_viewed(pull_id: &str, path: &str) -> WriteRequest {
        mark::<MarkViewed>(pull_id, path)
    }

    /// Clears the viewed mark on `path` of the pull request with node id `pull_id`.
    pub fn unmark_file_viewed(pull_id: &str, path: &str) -> WriteRequest {
        mark::<UnmarkViewed>(pull_id, path)
    }
}

fn mark<Q: GraphQlOperation>(pull_id: &str, path: &str) -> WriteRequest {
    WriteRequest::GraphQl {
        operation: Q::NAME.to_owned(),
        document: Q::DOCUMENT.to_owned(),
        variables: serde_json::json!({ "pullRequestId": pull_id, "path": path }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unknown_state_reads_as_unviewed() {
        let state: ViewedState = serde_json::from_value(serde_json::json!("SKIMMED")).unwrap();
        assert_eq!(state, ViewedState::Unviewed);
        let viewed = ViewedFiles::default();
        assert_eq!(viewed.state("missing.rs"), ViewedState::Unviewed);
    }
}
