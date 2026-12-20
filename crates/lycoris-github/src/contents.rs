//! A repository's README as GitHub has it ([`Client::readme`]), for a clone that cannot
//! show its own: a partial clone that never downloaded the file, or a commit whose tree
//! has none where GitHub still finds one (GitHub also looks in `.github/` and `docs/`).
//!
//! The clone is always asked first; this is the fallback, one REST `GET` with the raw
//! media type, so the body is the file itself and nothing needs decoding.
//!
//! [`Client::rendered_file`] asks for a Markdown file as GitHub renders it to HTML, for the
//! one thing the clone cannot give: the addresses of its images on other hosts (badges,
//! screenshots) through GitHub's image proxy, so showing them never contacts those hosts.
//! (Verified on the contents API with the `application/vnd.github.html+json` media type,
//! December 2026: every `<img>` on another host is `src="https://camo.githubusercontent.com/…"`
//! with `data-canonical-src` set to the address as written.)

use bytes::Bytes;
use http::Method;
use http::header::ACCEPT;

use crate::Client;
use crate::error::ApiError;
use crate::repos::RepoRef;

const ROUTE: &str = "GET /repos/{owner}/{repo}/readme?ref={sha}";

const RENDERED_ROUTE: &str = "GET /repos/{owner}/{repo}/contents/{path}?ref={sha}";

/// The media type that answers with the file's bytes.
const RAW: &str = "application/vnd.github.raw+json";

/// The media type that answers with a markup file rendered to HTML.
const HTML: &str = "application/vnd.github.html+json";

/// The largest rendered file read, in bytes: GitHub's HTML of a README is a few times its
/// Markdown.
pub const MAX_RENDERED_BYTES: u64 = 4 * MAX_README_BYTES;

/// The largest README read, in bytes: more than this is not a page to read in a column.
pub const MAX_README_BYTES: u64 = 1024 * 1024;

impl Client {
    /// The preferred README of `repo` at `rev` (a commit id, a branch or a tag; `None` for
    /// the default branch), as raw bytes. `Ok(None)` when the repository has no README
    /// there (GitHub's 404), or when it is larger than [`MAX_README_BYTES`].
    #[tracing::instrument(skip_all)]
    pub async fn readme(
        &self,
        repo: &RepoRef,
        rev: Option<&str>,
    ) -> Result<Option<Bytes>, ApiError> {
        let mut url = self.rest_url(&["repos", repo.owner.as_str(), repo.name.as_str(), "readme"]);
        if let Some(rev) = rev {
            url.query_pairs_mut().append_pair("ref", rev);
        }
        let request = self
            .request(Method::GET, url, ROUTE)?
            .header(ACCEPT, http::HeaderValue::from_static(RAW))
            .max_bytes(MAX_README_BYTES);
        match self.send_ok(request).await {
            Ok(response) => Ok(Some(response.body)),
            Err(ApiError::NotFound) => Ok(None),
            Err(ApiError::Transport(error)) if error.is_body_too_large() => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// The Markdown file at `path` of `repo` at `rev` (a commit id) as GitHub renders it to
    /// HTML (module docs). `Ok(None)` when GitHub does not have it there (a commit never
    /// pushed, a file it does not render) or the HTML is larger than
    /// [`MAX_RENDERED_BYTES`].
    #[tracing::instrument(skip_all)]
    pub async fn rendered_file(
        &self,
        repo: &RepoRef,
        path: &str,
        rev: &str,
    ) -> Result<Option<String>, ApiError> {
        let mut segments = vec!["repos", repo.owner.as_str(), repo.name.as_str(), "contents"];
        segments.extend(path.split('/').filter(|segment| !segment.is_empty()));
        let mut url = self.rest_url(&segments);
        url.query_pairs_mut().append_pair("ref", rev);
        let request = self
            .request(Method::GET, url, RENDERED_ROUTE)?
            .header(ACCEPT, http::HeaderValue::from_static(HTML))
            .max_bytes(MAX_RENDERED_BYTES);
        match self.send_ok(request).await {
            Ok(response) => Ok(Some(String::from_utf8_lossy(&response.body).into_owned())),
            Err(ApiError::NotFound) => Ok(None),
            Err(ApiError::Transport(error)) if error.is_body_too_large() => Ok(None),
            Err(error) => Err(error),
        }
    }
}
