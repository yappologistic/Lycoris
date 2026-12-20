//! One side of a binary file in a pull request, through the contents API
//! (`GET /repos/{owner}/{repo}/contents/{path}?ref={sha}`,
//! docs.github.com/en/rest/repos/contents#get-repository-content, read 2026-12-05), for the
//! media view of a diff when the clone does not have the objects.
//!
//! - **Bytes:** [`Client::raw_file`] asks for the raw media type
//!   (`application/vnd.github.raw+json`, served for files up to 100 MB) with a byte cap
//!   ([`Request::max_bytes`]): the transport stops reading past it and the answer is
//!   [`RawFile::TooLarge`], never a large body in memory.
//! - **Size alone:** [`Client::file_size`] asks for the object media type
//!   (`application/vnd.github.object+json`), whose `size` field is there for every file up to
//!   100 MB; its `content` is empty above 1 MB, so the body stays small. A video or another
//!   binary file shows its size without being downloaded.
//!
//! Both send the token like every other API call; GitHub answers 404 for a path the commit
//! does not have.

use bytes::Bytes;
use http::Method;
use http::header::ACCEPT;
use serde::Deserialize;
use url::Url;

use crate::Client;
use crate::client::decode;
use crate::error::ApiError;
use crate::repos::RepoRef;
use crate::transport::Request;

/// The route both reads are logged and decoded under.
const ROUTE: &str = "GET /repos/{owner}/{repo}/contents/{path}?ref={sha}";

/// The raw media type: the file's bytes.
const RAW: &str = "application/vnd.github.raw+json";

/// The object media type: the file's metadata, with `size` for files up to 100 MB.
const OBJECT: &str = "application/vnd.github.object+json";

/// The most bytes an object answer may take: a 1 MB file's base64 `content` plus its
/// metadata. Larger files come without `content`.
const MAX_OBJECT_BYTES: u64 = 2 * 1024 * 1024;

/// A file's bytes, or the fact that they are more than the caller takes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RawFile {
    /// The whole file.
    Bytes(Bytes),
    /// The file is larger than the cap asked for; nothing past the cap was read.
    TooLarge,
}

/// The fields of an object answer this crate reads.
#[derive(Deserialize)]
struct WireObject {
    size: u64,
}

impl Client {
    /// The bytes of `path` at commit `oid` in `repo`, when there are at most `max_bytes` of
    /// them (module docs).
    #[tracing::instrument(skip_all)]
    pub async fn raw_file(
        &self,
        repo: &RepoRef,
        oid: &str,
        path: &str,
        max_bytes: u64,
    ) -> Result<RawFile, ApiError> {
        let request = self
            .contents_request(repo, oid, path, RAW)?
            .max_bytes(max_bytes);
        match self.send_ok(request).await {
            Ok(response) => Ok(RawFile::Bytes(response.body)),
            Err(ApiError::Transport(error)) if error.is_body_too_large() => Ok(RawFile::TooLarge),
            Err(error) => Err(error),
        }
    }

    /// The size in bytes of `path` at commit `oid` in `repo`, without its contents (module
    /// docs).
    #[tracing::instrument(skip_all)]
    pub async fn file_size(&self, repo: &RepoRef, oid: &str, path: &str) -> Result<u64, ApiError> {
        let request = self
            .contents_request(repo, oid, path, OBJECT)?
            .max_bytes(MAX_OBJECT_BYTES);
        let response = self.send_ok(request).await?;
        let wire: WireObject = decode(ROUTE, &response.body)?;
        Ok(wire.size)
    }

    /// A contents request for `path` at `oid`, answered in the `accept` media type.
    fn contents_request(
        &self,
        repo: &RepoRef,
        oid: &str,
        path: &str,
        accept: &'static str,
    ) -> Result<Request, ApiError> {
        // A path no git tree can hold (an empty, `.` or `..` segment) asks for nothing: the
        // URL builder drops such segments, so `a/../b` would read `b`.
        if path
            .split('/')
            .any(|segment| matches!(segment, "" | "." | ".."))
        {
            return Err(ApiError::NotFound);
        }
        let mut url = self.contents_url(repo, path);
        url.query_pairs_mut().append_pair("ref", oid);
        Ok(self
            .request(Method::GET, url, ROUTE)?
            .header(ACCEPT, http::HeaderValue::from_static(accept)))
    }

    /// `/repos/{owner}/{repo}/contents/{path}`, each path segment escaped.
    fn contents_url(&self, repo: &RepoRef, path: &str) -> Url {
        let mut segments = vec!["repos", repo.owner.as_str(), repo.name.as_str(), "contents"];
        segments.extend(path.split('/'));
        self.rest_url(&segments)
    }
}
