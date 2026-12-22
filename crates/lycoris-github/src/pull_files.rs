//! The files a pull request changes, as REST lists them: `GET
//! /repos/{owner}/{repo}/pulls/{pull_number}/files` (docs.github.com/en/rest/pulls/pulls#list-pull-requests-files,
//! read 2026-12-05).
//!
//! - **Pages.** 100 files per page, followed through `Link` up to [`MAX_FILE_PAGES`]. GitHub
//!   lists at most [`MAX_PULL_FILES`] files; a pull request with more shows the first 3,000
//!   and says so ([`PullFiles::is_capped`]).
//! - **Patches.** Each file carries its unified-diff hunks (`patch`) without file headers.
//!   GitHub leaves `patch` out for binary files and for diffs too large to show; such a file
//!   still has its counts and status.
//! - **Revalidation.** The listing is a plain JSON array, so it keeps an ETag only while it
//!   fits one page (see [`crate::pagination`]); a longer one is read again in full when the
//!   caller's probe says the pull request changed.

use serde::{Deserialize, Serialize};

use crate::client::{FromBody, decode};
use crate::error::ApiError;
use crate::repos::RepoRef;
use crate::{Client, Fetched};

/// The most files GitHub lists for one pull request.
pub const MAX_PULL_FILES: usize = 3_000;

/// Pages of `FILES_PER_PAGE` read at most: exactly [`MAX_PULL_FILES`].
pub const MAX_FILE_PAGES: usize = 30;

/// Files per page, GitHub's maximum.
const FILES_PER_PAGE: &str = "100";

/// The route the files are read and decoded under.
const FILES_ROUTE: &str = "GET /repos/{owner}/{repo}/pulls/{pull_number}/files";

/// What happened to a file, as the REST `status` field says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileChange {
    /// The file is new.
    Added,
    /// The file is gone.
    Removed,
    /// The content changed.
    Modified,
    /// The file moved (`previous_path` is where from), possibly with changes.
    Renamed,
    /// The file was copied from `previous_path`.
    Copied,
    /// Only the mode changed.
    Changed,
    /// Listed without a change.
    Unchanged,
    /// A status this build does not know.
    #[serde(other)]
    Unknown,
}

/// One changed file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullFile {
    /// The path after the change (the path itself for a removed file).
    #[serde(rename = "filename")]
    pub path: String,
    /// Where a renamed or copied file came from.
    #[serde(
        rename = "previous_filename",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub previous_path: Option<String>,
    /// What happened to it.
    pub status: FileChange,
    /// Lines added.
    pub additions: u64,
    /// Lines removed.
    pub deletions: u64,
    /// The unified-diff hunks without file headers; `None` for a binary file or a diff too
    /// large for GitHub to show.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<String>,
    /// The blob after the change (before it, for a removed file).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha: Option<String>,
}

/// Every file a pull request changes, in GitHub's order (by path).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PullFiles {
    /// The files.
    pub files: Vec<PullFile>,
    /// The head commit GitHub listed them at, which numbers the lines of their patches; `None`
    /// when no file names it (every one was removed).
    pub head: Option<String>,
}

impl PullFiles {
    /// Whether GitHub stopped at its [`MAX_PULL_FILES`] limit, so the pull request may change
    /// more files than listed.
    pub fn is_capped(&self) -> bool {
        self.files.len() >= MAX_PULL_FILES
    }

    /// The file at `path`.
    pub fn get(&self, path: &str) -> Option<&PullFile> {
        self.files.iter().find(|file| file.path == path)
    }
}

/// A file as GitHub lists it: with the address of its content at the head.
#[derive(Deserialize)]
struct ListedFile {
    #[serde(flatten)]
    file: PullFile,
    #[serde(default)]
    contents_url: Option<String>,
}

impl ListedFile {
    /// The head commit, from `…/contents/<path>?ref=<commit>`. A removed file is not at the
    /// head, so its address is no answer.
    fn head(&self) -> Option<String> {
        if self.file.status == FileChange::Removed {
            return None;
        }
        let (_, commit) = self.contents_url.as_deref()?.rsplit_once("?ref=")?;
        let is_id = commit.len() >= 40 && commit.bytes().all(|byte| byte.is_ascii_hexdigit());
        is_id.then(|| commit.to_owned())
    }
}

impl FromBody for PullFiles {
    fn from_body(body: &[u8]) -> Result<PullFiles, ApiError> {
        let pages: Vec<Vec<ListedFile>> = decode(FILES_ROUTE, body)?;
        let listed: Vec<ListedFile> = pages.into_iter().flatten().collect();
        Ok(PullFiles {
            head: listed.iter().find_map(ListedFile::head),
            files: listed.into_iter().map(|listed| listed.file).collect(),
        })
    }
}

impl Client {
    /// The files pull request `number` in `repo` changes, every page up to
    /// [`MAX_FILE_PAGES`], conditional on `etag` (what an earlier [`Fetched::Fresh`]
    /// returned). A pull request that does not exist, or that the token cannot see, is
    /// [`ApiError::NotFound`].
    #[tracing::instrument(skip_all)]
    pub async fn pull_files(
        &self,
        repo: &RepoRef,
        number: u64,
        etag: Option<&str>,
    ) -> Result<Fetched<PullFiles>, ApiError> {
        let number = number.to_string();
        let mut url = self.rest_url(&["repos", &repo.owner, &repo.name, "pulls", &number, "files"]);
        url.query_pairs_mut()
            .append_pair("per_page", FILES_PER_PAGE);
        self.paged_fetched(url, FILES_ROUTE, etag, MAX_FILE_PAGES)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_listing_of_exactly_the_limit_is_capped() {
        let file = PullFile {
            path: "a.rs".to_owned(),
            previous_path: None,
            status: FileChange::Modified,
            additions: 1,
            deletions: 0,
            patch: None,
            sha: None,
        };
        let mut files = PullFiles {
            files: vec![file; MAX_PULL_FILES - 1],
            head: None,
        };
        assert!(!files.is_capped());
        files.files.push(files.files[0].clone());
        assert!(files.is_capped());
    }

    #[test]
    fn an_unknown_status_still_decodes() {
        let file: PullFile = serde_json::from_value(serde_json::json!({
            "filename": "a.rs", "status": "teleported", "additions": 0, "deletions": 0
        }))
        .unwrap();
        assert_eq!(file.status, FileChange::Unknown);
    }
}
